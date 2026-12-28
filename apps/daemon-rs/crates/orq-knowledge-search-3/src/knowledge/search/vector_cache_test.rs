//! Port of apps/daemon/src/knowledge/search/vector-cache.test.ts
use super::test_fakes::{SilentLogger, silent_logger};
use super::test_kit::next_ms;
use orq_knowledge_transfer_1::knowledge::search::vector_cache::{VectorCache, VectorCacheOptions};
use rt::testing::{TempDir, temp_dir};
use rt::{fs, json};
use std::collections::HashSet;
use std::rc::Rc;

fn h(digit: char) -> String {
    digit.to_string().repeat(64)
}
fn rows(count: usize, fill: usize) -> Rc<[f32]> {
    (0..count * 4).map(|i| (fill + i) as f32).collect()
}

fn dir() -> TempDir {
    temp_dir("kg-vectors-")
}

/// What a test varies: the model "m", the chunker "c1" and the embedding input "i1" unless it says otherwise.
struct With<'a> {
    model_id: &'a str,
    chunker: &'a str,
    input: &'a str,
    logger: Rc<SilentLogger>,
}
impl Default for With<'_> {
    fn default() -> Self {
        Self { model_id: "m", chunker: "c1", input: "i1", logger: silent_logger() }
    }
}
async fn open_with(dir: &TempDir, with: With<'_>) -> Rc<VectorCache> {
    let options = VectorCacheOptions {
        dir: dir.path().into(),
        model_id: with.model_id.into(),
        dimensions: 4,
        chunker: with.chunker.into(),
        input: with.input.into(),
        logger: Some(with.logger),
    };
    VectorCache::open(options).await
}
async fn open(dir: &TempDir) -> Rc<VectorCache> {
    open_with(dir, With::default()).await
}
/// A cache of these rows, flushed.
async fn filled(dir: &TempDir, held: &[(char, Rc<[f32]>)]) -> Rc<VectorCache> {
    let cache = open(dir).await;
    for (key, rows) in held {
        cache.put(&h(*key), rows.clone()).await.unwrap();
    }
    cache.flush().await.unwrap();
    cache
}

fn bins(dir: &TempDir) -> Vec<String> {
    let names = fs::sync::readdir(dir.path()).unwrap();
    names.into_iter().filter(|name| name.ends_with(".bin")).collect()
}
async fn size(path: &str) -> u64 {
    fs::stat(path).await.unwrap().size as u64
}

/// another chunker or embedding input version discards the cache; so does a manifest written before the input version
#[rt::test]
async fn another_version_discards_the_cache() {
    let first = dir();
    filled(&first, &[('1', rows(1, 1))]).await;
    assert!(open(&first).await.get(&h('1')).is_some(), "same versions: kept");
    let logger = silent_logger();
    let other = open_with(&first, With { input: "i2", logger: logger.clone(), ..With::default() }).await;
    assert_eq!(other.get(&h('1')), None);
    assert!(logger.lines.borrow().iter().any(|line| line.contains("embedding input")));
    // The discarded cache was replaced by an empty one for i2; back on i1 it is rebuilt again.
    assert_eq!(open(&first).await.get(&h('1')), None);

    let second = dir();
    filled(&second, &[('2', rows(1, 2))]).await;
    assert_eq!(open_with(&second, With { chunker: "c2", ..With::default() }).await.get(&h('2')), None);

    // A manifest from before `input` existed (no field) is from other embedding input.
    let third = dir();
    filled(&third, &[('3', rows(1, 3))]).await;
    let path = third.join("vectors.json");
    let mut manifest = json::parse(&fs::read_file_to_string(&path).await.unwrap()).unwrap();
    assert!(manifest.as_object_mut().unwrap().remove("input").is_some());
    fs::write_file(&path, json::stringify(&manifest)).await.unwrap();
    next_ms().await;
    assert_eq!(open(&third).await.get(&h('3')), None);
    assert!(bins(&third).is_empty(), "the old vector file is removed");
}

/// rows survive a reopen; an interrupted append past the manifest is cut off
#[rt::test]
async fn rows_survive_a_reopen() {
    let dir = dir();
    filled(&dir, &[('1', rows(2, 10)), ('2', rows(1, 20))]).await;
    let bin = dir.join(&bins(&dir)[0]);
    fs::append_file(&bin, [0_u8; 12]).await.unwrap(); // half a row, never in the manifest
    let again = open(&dir).await;
    assert_eq!(again.get(&h('1')), Some(rows(2, 10)));
    assert_eq!(again.get(&h('2')), Some(rows(1, 20)));
    assert_eq!(size(&bin).await, 3 * 4 * 4);
    assert_eq!(again.get(&h('3')), None);
}

/// rows whose write failed stay readable, and the bytes it left never shift the rows after them
#[rt::test]
async fn a_failed_append_shifts_no_later_row() {
    let dir = dir();
    let logger = silent_logger();
    let cache = open_with(&dir, With { logger: logger.clone(), ..With::default() }).await;
    cache.put(&h('1'), rows(1, 1)).await.unwrap();
    cache.flush().await.unwrap();
    let bin = dir.join(&bins(&dir)[0]);
    let aside = format!("{bin}.aside");
    fs::rename(&bin, &aside).await.unwrap();
    fs::mkdir(&bin, fs::MkdirOptions::RECURSIVE).await.unwrap(); // nothing can be appended to a directory
    cache.put(&h('2'), rows(1, 2)).await.unwrap();
    cache.put(&h('3'), rows(1, 3)).await.unwrap();
    assert_eq!(cache.get(&h('2')), Some(rows(1, 2)));
    assert_eq!(logger.lines.borrow().len(), 1, "logged once while it keeps failing");
    fs::rmdir(&bin).await.unwrap();
    fs::rename(&aside, &bin).await.unwrap();
    fs::append_file(&bin, [0_u8; 6]).await.unwrap(); // what a full disk took of the failed append
    cache.put(&h('4'), rows(1, 4)).await.unwrap();
    cache.flush().await.unwrap();
    let again = open(&dir).await;
    assert_eq!(again.get(&h('1')), Some(rows(1, 1)));
    assert_eq!(again.get(&h('2')), None);
    assert_eq!(again.get(&h('4')), Some(rows(1, 4)));
}

/// rows put but not flushed are dropped on reopen (the manifest is the truth)
#[rt::test]
async fn unflushed_rows_are_dropped_on_reopen() {
    let dir = dir();
    let cache = filled(&dir, &[('1', rows(1, 1))]).await;
    cache.put(&h('2'), rows(1, 2)).await.unwrap();
    let again = open(&dir).await;
    assert!(again.get(&h('1')).is_some());
    assert_eq!(again.get(&h('2')), None);
    again.put(&h('2'), rows(1, 3)).await.unwrap();
    again.flush().await.unwrap();
    assert_eq!(open(&dir).await.get(&h('2')), Some(rows(1, 3)));
}

/// another model, a corrupt manifest or a short file discards the cache
#[rt::test]
async fn anything_unexpected_discards_the_cache() {
    let first = dir();
    filled(&first, &[('1', rows(1, 1))]).await;
    assert_eq!(open_with(&first, With { model_id: "other", ..With::default() }).await.get(&h('1')), None);

    let second = dir();
    filled(&second, &[('1', rows(2, 1))]).await;
    fs::write_file(&second.join(&bins(&second)[0]), [0_u8; 8]).await.unwrap();
    let logger = silent_logger();
    let reopened = open_with(&second, With { logger: logger.clone(), ..With::default() }).await;
    assert_eq!(reopened.get(&h('1')), None);
    assert!(logger.lines.borrow().iter().any(|line| line.contains("shorter")));
    reopened.put(&h('1'), rows(1, 1)).await.unwrap();
    reopened.flush().await.unwrap();
    fs::write_file(&second.join("vectors.json"), "{invalid JSON").await.unwrap();
    assert_eq!(open(&second).await.get(&h('1')), None);
}

/// retain removes dead rows while preserving live rows after compaction and reopen
#[rt::test]
async fn retain_removes_dead_rows() {
    let dir = dir();
    let cache = filled(&dir, &[('1', rows(300, 1)), ('2', rows(1, 2))]).await;
    cache.retain(HashSet::from([h('2')])).await.unwrap();
    assert_eq!(cache.get(&h('1')), None);
    assert_eq!(cache.get(&h('2')), Some(rows(1, 2)));
    let after = bins(&dir);
    assert_eq!(after.len(), 1);
    assert_eq!(size(&dir.join(&after[0])).await, 16);
    let again = open(&dir).await;
    assert_eq!(again.get(&h('2')), Some(rows(1, 2)));
    assert_eq!(again.get(&h('1')), None);
}
