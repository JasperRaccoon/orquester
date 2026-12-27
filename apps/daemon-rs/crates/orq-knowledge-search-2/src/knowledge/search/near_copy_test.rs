//! The words a shingle is made of; near-copies themselves are held by similarity's tests. The expected values are what the TS module answers.
use super::{resemblance, shingles};
use indexmap::IndexSet;

/// Accents, compatibility forms, punctuation and case are aside; a text under 3 words is one shingle; a repeated shingle counts once.
#[test]
fn a_texts_shingles() {
    for (text, expected) in [
        ("", &[] as &[&str]),
        ("uno  dos", &["uno dos"]),
        ("Héllo, WÖRLD it's a ½ ②", &["hello world it", "world it s", "it s a", "s a 1", "a 1 2", "1 2 2"]),
        ("ΑΣ ΟΔΟΣ x", &["ας οδος x"]),
        ("a b a b a", &["a b a", "b a b"]),
        ("İx y ﬁn z", &["ix y fin", "y fin z"]),
        ("हिन्दी में लेख है", &["हनद म लख", "म लख ह"]),
    ] {
        assert_eq!(shingles(text).iter().collect::<Vec<_>>(), expected, "{text}");
    }
}

/// Shared over all, whichever set is the larger; 0 without any.
#[test]
fn resemblance_of_two_sets() {
    let set = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect::<IndexSet<String>>();
    let (small, large) = (set(&["a", "b"]), set(&["b", "c", "d"]));
    assert_eq!((resemblance(&small, &large), resemblance(&large, &small)), (0.25, 0.25));
    assert_eq!((resemblance(&small, &set(&[])), resemblance(&set(&[]), &set(&[]))), (0.0, 0.0));
}
