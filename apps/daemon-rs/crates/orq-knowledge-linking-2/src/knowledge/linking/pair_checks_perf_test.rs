//! Port of apps/daemon/src/knowledge/linking/pair-checks.perf.test.ts
//!
//! Pair-check candidates over ~3,000 linked entries at the real model's 384 dimensions: every pair is compared once, but what is kept stays bounded (each
//! entry's nearest few, the close pairs), and the event loop keeps turning when a deterministic clock says a work slice is due.
use super::*;
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorIndex;
use orq_knowledge_search_1::knowledge::search::fake_vector_index::FakeVectorIndex;
use orq_knowledge_search_3::knowledge::search::test_fakes::{cpu, cpu_floor, work_clock};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

const ENTRIES: usize = 3_000;
const DIMS: usize = 384;
const CLUSTER: usize = 40;
const TACTICS: usize = 12;

thread_local! {
    /// Bytes this thread has allocated and not freed (TS reads `heapUsed`): each test runs on a thread of its own.
    static HEAP: Cell<isize> = const { Cell::new(0) };
}
struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = HEAP.try_with(|heap| heap.set(heap.get() + layout.size() as isize));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        let _ = HEAP.try_with(|heap| heap.set(heap.get() - layout.size() as isize));
        unsafe { System.dealloc(at, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn heap_used() -> isize {
    HEAP.with(Cell::get)
}

fn prng(mut seed: u32) -> impl FnMut() -> f64 {
    move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(seed) / 2f64.powi(32)
    }
}

struct View {
    index: Rc<FakeVectorIndex>,
    concepts: HashMap<String, Rc<[KnowledgeConceptRef]>>,
}
impl KnowledgeLinkGraphView for View {
    fn vectors(&self) -> Rc<dyn KnowledgeVectorIndex> {
        self.index.clone()
    }
    fn concepts_of(&self, entry_id: &str) -> Rc<[KnowledgeConceptRef]> {
        self.concepts.get(entry_id).cloned().unwrap_or_default()
    }
    fn contradicting(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
}

/// What the event loop's turns saw.
struct Turns {
    running: Cell<bool>,
    turns: Cell<usize>,
    last: Cell<f64>,
    max_gap: Cell<f64>,
    peak: Cell<isize>,
}

/// pair-check candidates at 3,000 entries: bounded memory, and the event loop keeps turning
#[rt::test]
async fn candidates_at_3000_entries_are_bounded_and_yield() {
    let mut random = prng(11);
    let index = Rc::new(FakeVectorIndex::new()); // good = 0.5
    let mut concepts = HashMap::new();
    let centres: Vec<Vec<f64>> = (0..ENTRIES.div_ceil(CLUSTER)).map(|_| (0..DIMS).map(|_| random() - 0.5).collect()).collect();
    let mut ids = Vec::new();
    for i in 0..ENTRIES {
        let id = format!("ke_{i:06}");
        let cluster = i / CLUSTER;
        index.set(&id, [centres[cluster].iter().map(|x| (x + (random() - 0.5) * 0.3) as f32).collect()]);
        // Claims of one cluster share words, some turned around: every close pair runs the negation test.
        let claims = (0..TACTICS).map(|t| KnowledgeConceptRef {
            id: format!("tactic-{i}-{t}"),
            r#type: "Tactic".into(),
            name: format!("{} topic {cluster} angle {t} with proxy {}", if t % 3 == 0 { "Never post" } else { "Post" }, i % 7),
        });
        concepts.insert(id.clone(), claims.collect());
        ids.push(id);
    }
    // Entry vectors are computed once by the index, before the measurement.
    let rows: Vec<Rc<[f32]>> = ids.iter().map(|id| index.entry_vector(id).unwrap()).collect();
    let view = View { index, concepts };
    // TS allows 20 scans; an unoptimized build spends more on a slice's name comparisons against a scan's arithmetic. A search that never yields takes hundreds.
    let slice_budget = cpu_floor(|| {
        let mut sum = 0.0;
        for row in &rows {
            for d in 0..DIMS {
                sum += f64::from(rows[0][d]) * f64::from(row[d]);
            }
        }
        sum
    }) * 40.0;
    let baseline = heap_used();
    let clock = work_clock(1_024);
    let seen = Rc::new(Turns { running: Cell::new(true), turns: Cell::new(0), last: Cell::new(cpu()), max_gap: Cell::new(0.0), peak: Cell::new(baseline) });
    let loop_seen = seen.clone();
    rt::spawn(async move {
        loop {
            rt::promise::tick().await;
            let now = cpu();
            loop_seen.max_gap.set(loop_seen.max_gap.get().max(now - loop_seen.last.replace(now)));
            loop_seen.turns.set(loop_seen.turns.get() + 1);
            loop_seen.peak.set(loop_seen.peak.get().max(heap_used()));
            if !loop_seen.running.get() {
                break;
            }
        }
    })
    .detach();
    let candidates = pair_check_candidates(PairCheckCandidatesOptions {
        ids: &ids,
        view: &view,
        hash_of: &|id| Some(format!("h-{id}")),
        is_checked: &|_, _| false,
        recheck: &[],
        limit: 30,
        entry_of: None,
        body_of: None,
    })
    .await;
    seen.running.set(false);
    drop(clock);
    let peak = seen.peak.get().max(heap_used());

    assert_eq!(candidates.len(), 30);
    assert!(candidates.iter().all(|c| c.reason == PairCandidateReason::Negation), "close pairs whose claims turn each other around come first");
    assert!(seen.turns.get() > 20, "the event loop turned {} times", seen.turns.get());
    let max_gap = seen.max_gap.get();
    assert!(max_gap < slice_budget, "longest slice {max_gap:.1} CPU ms exceeds {slice_budget:.1} CPU ms (40 vector scans)");
    // Every pair both ways (the old neighbour lists) would be 9 million objects, several hundred MB.
    let grown = (peak - baseline) as f64 / 2f64.powi(20);
    assert!(grown < 150.0, "the heap grew by {grown:.0} MB");
}
