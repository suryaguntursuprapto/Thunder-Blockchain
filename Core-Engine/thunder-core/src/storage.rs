// ---------------------------------------------------------------------------
//  Thunder Blockchain — RocksDB Storage Layer
// ---------------------------------------------------------------------------
//  A thin wrapper around `rocksdb` providing a clean key-value API.
// ---------------------------------------------------------------------------

use rocksdb::{
    BlockBasedOptions, Cache, Direction, IteratorMode, Options, WriteBatch, WriteOptions, DB,
};

/// Bloom filter bits per key: about 1% of lookups for a key that is not
/// stored still read a block.
const BLOOM_BITS_PER_KEY: f64 = 10.0;

/// Bytes of recently read blocks kept in memory, per database.
const BLOCK_CACHE_BYTES: usize = 256 << 20;

/// Persistent key-value storage backed by RocksDB.
pub struct Storage {
    db: DB,
}

impl Storage {
    /// Open (or create) a RocksDB database at the given path.
    pub fn new(path: &str) -> Self {
        std::fs::create_dir_all(path).expect("failed to create storage directory");

        let mut opts = Options::default();
        opts.create_if_missing(true);
        // Keys are mostly hashes, looked up at random, and many lookups are
        // for one not stored yet (is this transaction new?). Without a filter
        // each of those reads blocks of every table from disk.
        let mut table = BlockBasedOptions::default();
        table.set_bloom_filter(BLOOM_BITS_PER_KEY, false);
        table.set_block_cache(&Cache::new_lru_cache(BLOCK_CACHE_BYTES));
        opts.set_block_based_table_factory(&table);

        let db = DB::open(&opts, path).expect("failed to open RocksDB");
        Self { db }
    }

    /// Apply all writes or none, even if the process or machine dies halfway.
    /// `None` deletes the key. Returns once the data is on disk.
    pub fn write_batch(&self, writes: &[(Vec<u8>, Option<Vec<u8>>)]) {
        self.write_batch_with(writes, true);
    }

    /// `write_batch`, but returns before the data is on disk: a crash of the
    /// machine (not of the process) may lose it, never half of it.
    pub fn write_batch_unsynced(&self, writes: &[(Vec<u8>, Option<Vec<u8>>)]) {
        self.write_batch_with(writes, false);
    }

    fn write_batch_with(&self, writes: &[(Vec<u8>, Option<Vec<u8>>)], sync: bool) {
        let mut batch = WriteBatch::default();
        for (key, value) in writes {
            match value {
                Some(value) => batch.put(key, value),
                None => batch.delete(key),
            }
        }
        let mut options = WriteOptions::default();
        options.set_sync(sync);
        self.db
            .write_opt(batch, &options)
            .expect("RocksDB batch write failed");
    }

    /// All entries whose key starts with `prefix`, in key order.
    pub fn scan_prefix(&self, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.db
            .iterator(IteratorMode::From(prefix, Direction::Forward))
            .map(|entry| entry.expect("RocksDB scan failed"))
            .take_while(|(key, _)| key.starts_with(prefix))
            .map(|(key, value)| (key.into_vec(), value.into_vec()))
            .collect()
    }

    /// The last `limit` entries whose key starts with `prefix`, newest key
    /// first. Reads only what it returns.
    pub fn scan_prefix_rev(&self, prefix: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        // The smallest key above every key with this prefix.
        let mut end = prefix.to_vec();
        while let Some(last) = end.pop() {
            if last < 0xff {
                end.push(last + 1);
                break;
            }
        }
        let mode = if end.is_empty() {
            IteratorMode::End
        } else {
            IteratorMode::From(&end, Direction::Reverse)
        };
        self.db
            .iterator(mode)
            .map(|entry| entry.expect("RocksDB scan failed"))
            .skip_while(|(key, _)| !key.starts_with(prefix) && key.as_ref() >= prefix)
            .take_while(|(key, _)| key.starts_with(prefix))
            .take(limit)
            .map(|(key, value)| (key.into_vec(), value.into_vec()))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.db.iterator(IteratorMode::Start).next().is_none()
    }

    /// Store a key-value pair.
    pub fn put(&self, key: &[u8], value: &[u8]) {
        self.db.put(key, value).expect("RocksDB put failed");
    }

    /// Retrieve the value for a key. Returns `None` if not found.
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.db.get(key).unwrap_or(None)
    }

    /// Delete a key.
    pub fn delete(&self, key: &[u8]) {
        self.db.delete(key).expect("RocksDB delete failed");
    }

    /// Check whether a key exists.
    pub fn contains(&self, key: &[u8]) -> bool {
        // Pinned: the value is not copied out.
        self.db.get_pinned(key).unwrap_or(None).is_some()
    }

    /// Force a flush to disk. (RocksDB flushes atomically)
    pub fn flush(&self) {
        self.db.flush().expect("RocksDB flush failed");
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_storage() -> Storage {
        let dir = std::env::temp_dir().join(format!("thunder_rocks_{}", rand::random::<u64>()));
        Storage::new(dir.to_str().unwrap())
    }

    #[test]
    fn test_put_get() {
        let store = temp_storage();
        store.put(b"key1", b"value1");
        assert_eq!(store.get(b"key1"), Some(b"value1".to_vec()));
    }

    #[test]
    fn test_get_nonexistent() {
        let store = temp_storage();
        assert_eq!(store.get(b"nonexistent"), None);
    }

    #[test]
    fn test_delete() {
        let store = temp_storage();
        store.put(b"key2", b"value2");
        store.delete(b"key2");
        assert_eq!(store.get(b"key2"), None);
    }

    #[test]
    fn test_overwrite() {
        let store = temp_storage();
        store.put(b"key3", b"old");
        store.put(b"key3", b"new");
        assert_eq!(store.get(b"key3"), Some(b"new".to_vec()));
    }

    #[test]
    fn test_batch_and_prefix_scan() {
        let store = temp_storage();
        assert!(store.is_empty());
        store.put(b"b:1", b"old");
        store.write_batch(&[
            (b"a:2".to_vec(), Some(b"y".to_vec())),
            (b"a:1".to_vec(), Some(b"x".to_vec())),
            (b"b:1".to_vec(), None),
        ]);
        assert_eq!(
            store.scan_prefix(b"a:"),
            vec![
                (b"a:1".to_vec(), b"x".to_vec()),
                (b"a:2".to_vec(), b"y".to_vec())
            ]
        );
        assert!(!store.contains(b"b:1"));
    }

    #[test]
    fn test_reverse_prefix_scan() {
        let s = temp_storage();
        for key in [b"a:1".as_slice(), b"b:1", b"b:2", b"b:3", b"b\xff", b"c:1"] {
            s.put(key, b"v");
        }
        let keys = |prefix: &[u8], limit| -> Vec<Vec<u8>> {
            s.scan_prefix_rev(prefix, limit)
                .into_iter()
                .map(|(k, _)| k)
                .collect()
        };
        assert_eq!(keys(b"b:", 2), vec![b"b:3".to_vec(), b"b:2".to_vec()]);
        assert_eq!(keys(b"b:", 10).len(), 3);
        assert_eq!(keys(b"b", 10).len(), 4);
        assert_eq!(keys(b"c:", 10), vec![b"c:1".to_vec()]);
        assert!(keys(b"d:", 10).is_empty());
        assert!(keys(b"b:", 0).is_empty());
    }

    #[test]
    fn test_contains() {
        let store = temp_storage();
        assert!(!store.contains(b"key4"));
        store.put(b"key4", b"val");
        assert!(store.contains(b"key4"));
    }

    /// Keys in tables on disk (where the bloom filter answers), also after
    /// the database is opened again: every stored key is found, and none of
    /// the others.
    #[test]
    fn test_contains_in_flushed_tables() {
        let dir = std::env::temp_dir().join(format!("thunder_rocks_{}", rand::random::<u64>()));
        let path = dir.to_str().unwrap();
        let key = |i: u32| crate::crypto::hash_sha3_256(&i.to_le_bytes()).to_vec();
        {
            let store = Storage::new(path);
            for part in 0..4u32 {
                let writes: Vec<_> = (part * 500..(part + 1) * 500)
                    .map(|i| (key(i), Some(vec![i as u8; 100])))
                    .collect();
                store.write_batch(&writes);
                store.flush();
            }
        }
        let store = Storage::new(path);
        assert!((0..2000).all(|i| store.contains(&key(i))));
        assert!((2000..6000).all(|i| !store.contains(&key(i))));
        assert_eq!(store.get(&key(7)), Some(vec![7; 100]));
    }
}
