//! SQLite 索引：文件状态缓存（免得每次重算哈希）和全文搜索。
//!
//! 里面没有任何独有的信息，文件损坏、版本不符或被删掉时直接重建。

use crate::{
    error::{Error, IoContext, Result},
    fsx::{self, Stat},
    layout::Entry,
    scan::Node,
    text,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

/// 更大的文本只索引开头这么多。
pub const TEXT_INDEX_LIMIT: usize = 5 * 1024 * 1024;
/// 表结构或文本提取规则变了就加一。
const SCHEMA: i64 = 1;
/// 记在 `size` 里，表示这一行还没有提取过文本。
const BARE: i64 = -1;

pub(crate) struct Index {
    db: Connection,
}

pub(crate) struct Row {
    pub rowid: i64,
    pub entry: Entry,
    /// 为 `None` 时下次扫描要重新算哈希。
    pub stat: Option<Stat>,
    /// 文本太大，只索引了开头。
    pub partial: bool,
}

impl Index {
    pub fn file(dir: &Path, root: &Path) -> PathBuf {
        let hash = blake3::hash(root.as_os_str().as_encoded_bytes()).to_hex();
        dir.join(format!("{}.db", &hash[..16]))
    }

    pub fn delete(file: &Path) -> Result<()> {
        for suffix in ["", "-wal", "-shm"] {
            let mut name = file.as_os_str().to_os_string();
            name.push(suffix);
            match fs::remove_file(&name) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(Error::Corrupt(format!(
                        "删不掉旧索引 {}：{e}。索引只是缓存，资料不受影响；请用户检查或移走这个位置，之后会自动重建",
                        Path::new(&name).display()
                    )));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn open(file: &Path) -> Result<Index> {
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir).at("新建索引目录", dir)?;
        }
        // 位置被目录占用、没有权限之类，重建也解决不了，不能让人去运行 reindex。
        let db = Connection::open(file).map_err(|e| {
            Error::Corrupt(format!(
                "打不开索引文件 {}：{e}。索引只是缓存，资料不受影响；请用户检查或移走这个位置，之后会自动重建",
                file.display()
            ))
        })?;
        db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        db.execute_batch("PRAGMA synchronous = NORMAL")?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA {
            db.execute_batch(&format!(
                "BEGIN;
                 DROP TABLE IF EXISTS files;
                 DROP TABLE IF EXISTS body;
                 CREATE TABLE files(
                     id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, entry TEXT NOT NULL,
                     size INTEGER, mtime INTEGER, ctime INTEGER, ino INTEGER, settled INTEGER NOT NULL,
                     partial INTEGER NOT NULL);
                 CREATE VIRTUAL TABLE body USING fts5(text, tokenize = 'trigram');
                 PRAGMA user_version = {SCHEMA};
                 COMMIT;"
            ))?;
        }
        Ok(Index { db })
    }

    /// 把现在的内容完整地复制成另一个索引文件。
    pub fn copy_to(&self, file: &Path) -> Result<()> {
        let path = file.to_str().ok_or_else(|| Error::Config("索引目录的路径不是 UTF-8".into()))?;
        self.db.execute("VACUUM INTO ?1", [path])?;
        Ok(())
    }

    pub fn begin(&self) -> Result<()> {
        Ok(self.db.execute_batch("BEGIN IMMEDIATE")?)
    }

    pub fn commit(&self) -> Result<()> {
        Ok(self.db.execute_batch("COMMIT")?)
    }

    pub fn rows(&self) -> Result<HashMap<String, Row>> {
        let mut query =
            self.db.prepare("SELECT path, id, entry, size, mtime, ctime, ino, settled, partial FROM files")?;
        let mut rows = query.query([])?;
        let mut out = HashMap::new();
        while let Some(r) = rows.next()? {
            // 读不懂的行当作没有，扫描时会重写。
            let Ok(entry) = serde_json::from_str(&r.get::<_, String>(2)?) else { continue };
            let stat = Stat {
                size: r.get::<_, i64>(3)? as u64,
                mtime_ns: r.get(4)?,
                ctime_ns: r.get(5)?,
                ino: r.get::<_, i64>(6)? as u64,
            };
            let stat = r.get::<_, bool>(7)?.then_some(stat);
            out.insert(r.get(0)?, Row { rowid: r.get(1)?, entry, stat, partial: r.get(8)? });
        }
        Ok(out)
    }

    /// 只留下附加信息，内容等文件重新读得到时再提取。
    pub fn keep(&self, path: &str, entry: &Entry) -> Result<()> {
        let json = serde_json::to_string(entry).expect("内部结构总能转成 JSON");
        self.db.execute(
            "INSERT OR REPLACE INTO files VALUES (NULL, ?1, ?2, ?3, 0, 0, 0, 0, 0)",
            params![path, json, BARE],
        )?;
        Ok(())
    }

    /// 写入一行；`file` 是磁盘上的文件，内容变了才重新提取文本。
    pub fn put(&self, node: &Node, file: &Path) -> Result<()> {
        let (path, entry) = (node.path.to_string(), &node.entry);
        let old: Option<(i64, String, bool)> = self
            .db
            .query_row(
                "SELECT id, entry, partial FROM files WHERE path = ?1 AND size <> ?2",
                params![path, BARE],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((rowid, json, partial)) = old
            && serde_json::from_str::<Entry>(&json).is_ok_and(|e| e.hash == entry.hash)
        {
            return self.write_row(Some(rowid), &path, node, partial).map(drop);
        }
        self.remove(&path)?;
        let doc = extract(file);
        let rowid = self.write_row(None, &path, node, doc.as_ref().is_some_and(|d| d.1))?;
        if let Some((text, _)) = doc {
            self.db.prepare_cached("INSERT INTO body(rowid, text) VALUES (?1, ?2)")?.execute(params![rowid, text])?;
        }
        Ok(())
    }

    fn write_row(&self, rowid: Option<i64>, path: &str, node: &Node, partial: bool) -> Result<i64> {
        let stat = node.stat;
        let json = serde_json::to_string(&node.entry).expect("内部结构总能转成 JSON");
        self.db.prepare_cached("INSERT OR REPLACE INTO files VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")?.execute(
            params![
                rowid,
                path,
                json,
                stat.size as i64,
                stat.mtime_ns,
                stat.ctime_ns,
                stat.ino as i64,
                node.settled,
                partial
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn remove(&self, path: &str) -> Result<()> {
        self.db.execute("DELETE FROM body WHERE rowid = (SELECT id FROM files WHERE path = ?1)", [path])?;
        self.db.execute("DELETE FROM files WHERE path = ?1", [path])?;
        Ok(())
    }

    /// 内容里包含 `term` 的行。trigram 索引查不了少于三个字符的词，这时逐份比对原文。
    pub fn matching(&self, term: &str) -> Result<Vec<i64>> {
        let (sql, arg) = if term.chars().count() >= 3 {
            ("SELECT rowid FROM body WHERE body MATCH ?1", format!("\"{}\"", term.replace('"', "\"\"")))
        } else {
            let escaped = term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            ("SELECT rowid FROM body WHERE text LIKE ?1 ESCAPE '\\'", format!("%{escaped}%"))
        };
        let mut query = self.db.prepare_cached(sql)?;
        let rows = query.query_map([arg], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn text(&self, rowid: i64) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT text FROM body WHERE rowid = ?1", [rowid], |r| r.get(0)).optional()?)
    }
}

/// 返回文本和"是否只取了开头"；不是文本或读不出来时没有。
fn extract(file: &Path) -> Option<(String, bool)> {
    let file = fsx::open_plain(file).ok()?;
    let mut bytes = Vec::new();
    (&file).take(TEXT_INDEX_LIMIT as u64 + 1).read_to_end(&mut bytes).ok()?;
    let partial = bytes.len() > TEXT_INDEX_LIMIT;
    if partial {
        bytes.truncate(TEXT_INDEX_LIMIT);
        // 尽量停在行尾，免得切断多字节字符。
        if let Some(end) = bytes.iter().rposition(|&b| b == b'\n') {
            bytes.truncate(end + 1);
        }
    }
    Some((text::decode(&bytes, partial)?.content, partial))
}
