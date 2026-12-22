//! 文件系统小工具：暂存、原子写、不覆盖的改名。

use crate::{
    error::{Error, IoContext, Result},
    names::printable,
};
use rustix::fs::{CWD, OFlags, RenameFlags, renameat_with};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// 用来判断文件有没有动过。带上 ctime 和 inode，保留了 mtime 的改动也能发现。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stat {
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub ino: u64,
}

impl From<&Metadata> for Stat {
    fn from(m: &Metadata) -> Stat {
        Stat {
            size: m.size(),
            mtime_ns: m.mtime().saturating_mul(1_000_000_000).saturating_add(m.mtime_nsec()),
            ctime_ns: m.ctime().saturating_mul(1_000_000_000).saturating_add(m.ctime_nsec()),
            ino: m.ino(),
        }
    }
}

impl Stat {
    /// 刚改过的文件可能在同一个时间刻度内再次被改而看不出来，这时下次要重新算哈希。
    pub fn settled(&self) -> bool {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos() as i64;
        now.saturating_sub(self.ctime_ns) > 50_000_000
    }
}

/// 暂存目录里的一个完整文件，用完未改名就自动删除。
#[derive(Debug)]
pub(crate) struct Staged {
    pub path: PathBuf,
    pub hash: String,
    pub size: u64,
    placed: bool,
}

impl Staged {
    pub fn placed(mut self) {
        self.placed = true;
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.placed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn stage(tmp: &Path, input: &mut dyn Read) -> Result<Staged> {
    let path = tmp.join(new_id());
    let mut file = OpenOptions::new().write(true).create_new(true).open(&path).at("创建临时文件", &path)?;
    let mut staged = Staged { path, hash: String::new(), size: 0, placed: false };
    let (hash, size) = hash_copy(input, &mut file).at("写入临时文件", &staged.path)?;
    file.sync_data().at("写入临时文件", &staged.path)?;
    staged.hash = hash;
    staged.size = size;
    Ok(staged)
}

pub(crate) fn hash_copy(input: &mut dyn Read, output: &mut dyn Write) -> io::Result<(String, u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0; 256 * 1024];
    let mut size = 0;
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => return Ok((hasher.finalize().to_hex().to_string(), size)),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        hasher.update(&buf[..n]);
        output.write_all(&buf[..n])?;
        size += n as u64;
    }
}

/// 打开普通文件；末级是符号链接、管道或设备时拒绝。
pub(crate) fn open_plain(path: &Path) -> io::Result<File> {
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32;
    let file = OpenOptions::new().read(true).custom_flags(flags).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "不是普通文件"));
    }
    Ok(file)
}

pub(crate) fn write_json<T: Serialize>(tmp: &Path, dest: &Path, value: &T) -> Result<()> {
    let mut text = serde_json::to_vec_pretty(value).expect("内部结构总能转成 JSON");
    text.push(b'\n');
    let staged = stage(tmp, &mut text.as_slice())?;
    fs::rename(&staged.path, dest).at("写入", dest)?;
    staged.placed();
    Ok(())
}

/// 存放路径里各种 JSON 文件的格式版本。
pub(crate) const FORMAT: u32 = 1;

/// 文件不存在返回 `Ok(None)`；内容不合格返回 `Corrupt`；由更新版本的软件写入时报错，绝不改动它。
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let mut text = Vec::new();
    match open_plain(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file.at("读取", path)?.read_to_end(&mut text).at("读取", path)?,
    };
    let shown = printable(&path.display().to_string());
    let broken = |e| Error::Corrupt(format!("{shown} 的内容不正确：{e}"));
    let value: serde_json::Value = serde_json::from_slice(&text).map_err(broken)?;
    if value.get("format").and_then(|f| f.as_u64()).is_some_and(|f| f > FORMAT.into()) {
        return Err(Error::BadRoot(format!("{shown} 由更新版本的 Satchel 写入，请升级后再用")));
    }
    serde_json::from_value(value).map(Some).map_err(broken)
}

/// 损坏的文件改名留在原处供人查看，这里给出新名字。
pub(crate) fn aside_name(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".bad-{}", new_id()));
    path.with_file_name(name)
}

/// 是目录，而且不是指向目录的符号链接。
pub(crate) fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// 目标已存在时返回 `AlreadyExists`，绝不覆盖。
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::io::Errno;
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        // 文件系统不支持时用硬链接，同样不会覆盖。
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
            fs::hard_link(from, to)?;
            fs::remove_file(from)
        }
        other => Ok(other?),
    }
}

/// 原子交换两个文件。文件系统或内核不支持时返回 `Ok(false)`，什么都没动。
pub(crate) fn exchange(a: &Path, b: &Path) -> io::Result<bool> {
    use rustix::io::Errno;
    #[cfg(test)]
    if hook::exchange_disabled() {
        return Ok(false);
    }
    match renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(true),
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn hash_file(path: &Path) -> io::Result<(String, u64)> {
    hash_copy(&mut open_plain(path)?, &mut io::sink())
}

/// 测试用的插入点：在关键步骤之间模拟外部改动或进程被杀。正式编译时什么也不做。
#[cfg(not(test))]
pub(crate) fn checkpoint(_: &str) {}
#[cfg(test)]
pub(crate) use hook::checkpoint;

/// 12 位随机编号，只含小写字母和数字。
pub(crate) fn new_id() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = [0u8; 12];
    let mut filled = 0;
    while filled < bytes.len() {
        match rustix::rand::getrandom(&mut bytes[filled..], rustix::rand::GetRandomFlags::empty()) {
            Ok(n) => filled += n,
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => panic!("取不到随机数：{e}"),
        }
    }
    bytes.iter().map(|b| ALPHABET[(b & 31) as usize] as char).collect()
}

/// 编号会用来拼路径，读入时必须检查。
pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

pub(crate) fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 清理被杀进程留下的临时文件。只删一天以前的，避免碰到别的进程正在写的。
pub(crate) fn clean_tmp(tmp: &Path) {
    let Ok(entries) = fs::read_dir(tmp) else { return };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > Duration::from_secs(24 * 3600)));
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
pub(crate) mod hook {
    use std::cell::{Cell, RefCell};

    type Hook = Box<dyn FnMut(&str)>;
    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
        static NO_EXCHANGE: Cell<bool> = const { Cell::new(false) };
    }

    pub fn checkpoint(step: &str) {
        // 执行期间取出来，钩子里再触发时不会重入。
        let hook = HOOK.with_borrow_mut(Option::take);
        if let Some(mut hook) = hook {
            hook(step);
            HOOK.with_borrow_mut(|h| *h = Some(hook));
        }
    }

    pub fn set(hook: impl FnMut(&str) + 'static) {
        HOOK.with_borrow_mut(|h| *h = Some(Box::new(hook)));
    }

    pub fn clear() {
        HOOK.with_borrow_mut(|h| *h = None);
        NO_EXCHANGE.set(false);
    }

    pub fn disable_exchange() {
        NO_EXCHANGE.set(true);
    }

    pub fn exchange_disabled() -> bool {
        NO_EXCHANGE.get()
    }
}
