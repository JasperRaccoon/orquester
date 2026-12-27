use super::{FakeVectorIndex, axis};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorIndex;

/// A chunk of fewer dimensions than the query has no score (TS reads past its end: NaN), so it is no hit even with no floor.
#[test]
fn a_chunk_shorter_than_the_query_is_no_hit() {
    let index = FakeVectorIndex::new();
    index.set("ke_short", [axis(2, 0)]).set("ke_whole", [axis(3, 0)]);
    let hits = index.search(&axis(3, 0), &|_| true, 10, Some(-1.0));
    assert_eq!(hits.iter().map(|hit| hit.entry_id.as_str()).collect::<Vec<_>>(), ["ke_whole"]);
}
