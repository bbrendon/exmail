//! Content-addressed file store for raw messages.
//!
//! Layout: `<root>/ab/cd/<remaining 60 hex>` named by the SHA-256 of the *uncompressed* message, so equal
//! messages share one file whatever the compression setting. Two directory levels (65,536 leaf
//! directories) keep directories small at hundreds of millions of files. Files written by older versions
//! at `<root>/ab/<62 hex>` are still read.
//!
//! Compression is optional (`Compression::Zstd`): leave it off when the filesystem compresses (ZFS,
//! Btrfs). Each file is self-describing: a zstd frame starts with the magic `28 B5 2F FD`, which no
//! RFC 5322 message can start with, so turning compression on or off never needs a conversion.

use crate::Result;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// Messages smaller than this are stored as is: compression would not save a filesystem block.
const MIN_COMPRESS: usize = 1024;

/// Whether new message files are compressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Compression {
    #[default]
    None,
    /// zstd at the given level (1-19; 3 is a good default).
    Zstd(i32),
}

#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
    compression: Compression,
    /// fsync new files and their directories before `put` returns (see `Durability::Full`).
    durable: bool,
}

impl BlobStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_compression(root, Compression::None)
    }

    pub fn with_compression(root: impl Into<PathBuf>, compression: Compression) -> Self {
        Self {
            root: root.into(),
            compression,
            durable: false,
        }
    }

    /// With `durable`, `put` returns only once the file and its directory entries are on stable storage.
    pub fn durable(mut self, durable: bool) -> Self {
        self.durable = durable;
        self
    }

    fn path(&self, hash: &str) -> PathBuf {
        self.root
            .join(&hash[..2])
            .join(&hash[2..4])
            .join(&hash[4..])
    }

    fn legacy_path(&self, hash: &str) -> PathBuf {
        self.root.join(&hash[..2]).join(&hash[2..])
    }

    fn check(hash: &str) -> Result<()> {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(crate::Error::Invalid(format!("bad blob hash {hash:?}")));
        }
        Ok(())
    }

    /// Where the file for `hash` is, if it exists (current or legacy layout).
    async fn existing(&self, hash: &str) -> Result<Option<PathBuf>> {
        for p in [self.path(hash), self.legacy_path(hash)] {
            if tokio::fs::try_exists(&p).await? {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    /// Stores `data` (if not already present) and returns its hash.
    ///
    /// An existing file gets its modification time refreshed: garbage collection only deletes
    /// unreferenced files that have not been touched for a while, so a message being stored again
    /// right now is never collected between this call and the database insert that references it.
    pub async fn put(&self, data: &[u8]) -> Result<String> {
        let hash = hex::encode(Sha256::digest(data));
        if let Some(path) = self.existing(&hash).await? {
            touch(&path, self.durable).await?;
            return Ok(hash);
        }
        let path = self.path(&hash);
        let dir = path.parent().expect("blob path has a parent");
        // Directories created now must have their own entries made durable too (blobs/ab, blobs/ab/cd).
        let new_dirs = self.durable && !tokio::fs::try_exists(dir).await?;
        tokio::fs::create_dir_all(dir).await?;
        let bytes = match self.compression {
            Compression::Zstd(level) if data.len() >= MIN_COMPRESS => {
                let raw = data.to_vec();
                let packed = tokio::task::spawn_blocking(move || zstd::bulk::compress(&raw, level))
                    .await
                    .map_err(std::io::Error::other)??;
                if packed.len() < data.len() {
                    packed
                } else {
                    data.to_vec()
                }
            }
            _ => data.to_vec(),
        };
        // Write to a temp name then rename, so a crash never leaves a truncated blob under its final name.
        let tmp = dir.join(format!(
            ".{}.tmp{}.{}",
            &hash[4..],
            std::process::id(),
            unique()
        ));
        if self.durable {
            use tokio::io::AsyncWriteExt;
            let mut f = tokio::fs::File::create(&tmp).await?;
            f.write_all(&bytes).await?;
            f.sync_all().await?;
            drop(f);
        } else {
            tokio::fs::write(&tmp, &bytes).await?;
        }
        tokio::fs::rename(&tmp, &path).await?;
        if self.durable {
            sync_dir(dir).await?;
            if new_dirs {
                // blobs/ab/cd was created: sync blobs/ab and blobs (conservatively, whichever was new).
                if let Some(ab) = dir.parent() {
                    sync_dir(ab).await?;
                    if let Some(root) = ab.parent() {
                        sync_dir(root).await?;
                    }
                }
            }
        }
        Ok(hash)
    }

    /// The message bytes (decompressed if the file is compressed).
    pub async fn get(&self, hash: &str) -> Result<Vec<u8>> {
        Self::check(hash)?;
        let bytes = match tokio::fs::read(self.path(hash)).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tokio::fs::read(self.legacy_path(hash)).await?
            }
            Err(e) => return Err(e.into()),
        };
        if bytes.starts_with(&ZSTD_MAGIC) {
            let out = tokio::task::spawn_blocking(move || zstd::stream::decode_all(&bytes[..]))
                .await
                .map_err(std::io::Error::other)??;
            return Ok(out);
        }
        Ok(bytes)
    }

    /// At most the first `max` bytes of the message (decompressed if the file is compressed): reads and
    /// decompresses only as much of the file as that needs.
    pub async fn get_prefix(&self, hash: &str, max: usize) -> Result<Vec<u8>> {
        Self::check(hash)?;
        let (path, legacy) = (self.path(hash), self.legacy_path(hash));
        let out = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
            use std::io::Read;
            let file = match std::fs::File::open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::File::open(&legacy)?,
                Err(e) => return Err(e),
            };
            let mut file = std::io::BufReader::new(file);
            let mut magic = [0u8; 4];
            let mut n = 0;
            while n < 4 {
                match file.read(&mut magic[n..])? {
                    0 => break,
                    k => n += k,
                }
            }
            let mut out = Vec::new();
            if n == 4 && magic == ZSTD_MAGIC {
                let chained = std::io::Cursor::new(magic).chain(file);
                zstd::stream::read::Decoder::new(chained)?.take(max as u64).read_to_end(&mut out)?;
            } else {
                out.extend_from_slice(&magic[..n.min(max)]);
                file.take(max.saturating_sub(n) as u64).read_to_end(&mut out)?;
            }
            Ok(out)
        })
        .await
        .map_err(std::io::Error::other)??;
        Ok(out)
    }

    /// Deletes the file for `hash` if it was last touched before `cutoff`. Returns whether it was deleted.
    pub(crate) async fn remove_if_older(&self, hash: &str, cutoff: SystemTime) -> Result<bool> {
        Self::check(hash)?;
        let Some(path) = self.existing(hash).await? else {
            return Ok(true);
        };
        let modified = tokio::fs::metadata(&path).await?.modified()?;
        if modified >= cutoff {
            return Ok(false);
        }
        match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e.into()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// fsyncs a directory so that a created or renamed entry in it survives a power loss.
async fn sync_dir(dir: &Path) -> std::io::Result<()> {
    tokio::fs::File::open(dir).await?.sync_all().await
}

async fn touch(path: &Path, durable: bool) -> Result<()> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let f = std::fs::File::options().write(true).open(&path)?;
        f.set_modified(SystemTime::now())?;
        // A file found under its final name may come from a run with durability off: make it stable now.
        if durable {
            f.sync_all()?;
        }
        Ok::<_, std::io::Error>(())
    })
    .await
    .map_err(std::io::Error::other)??;
    Ok(())
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn prefix_reads_plain_and_compressed_files() {
        let raw: Vec<u8> = (0..200_000u32).flat_map(|i| format!("line {i}\r\n").into_bytes()).collect();
        for compression in [Compression::None, Compression::Zstd(3)] {
            let dir = tempfile::tempdir().unwrap();
            let blobs = BlobStore::with_compression(dir.path(), compression);
            let hash = blobs.put(&raw).await.unwrap();
            assert_eq!(blobs.get_prefix(&hash, 1000).await.unwrap(), raw[..1000]);
            assert_eq!(blobs.get_prefix(&hash, 2).await.unwrap(), raw[..2]);
            assert_eq!(blobs.get_prefix(&hash, usize::MAX).await.unwrap(), raw);
            let small = blobs.put(b"ab").await.unwrap();
            assert_eq!(blobs.get_prefix(&small, 10).await.unwrap(), b"ab");
        }
    }
}
