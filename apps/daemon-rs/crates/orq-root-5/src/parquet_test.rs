//! Port of apps/daemon/src/parquet.test.ts, and a sorted window over a footer with an impossible row count.
use super::*;

const GROUPS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../parquet-js/tests/golden/files/groups.parquet");

/// a long cell is never cut inside a character
#[test]
fn a_long_cell_is_never_cut_inside_a_character() {
    let cell = serialize_cell(&Value::string(format!("{}😀b", "a".repeat(499))));
    assert_eq!(cell, json::Value::from(format!("{}…", "a".repeat(499))));
}

#[rt::test]
async fn a_row_group_with_an_impossible_row_count_does_not_break_the_other_groups() -> Result<()> {
    let file = async_buffer_from_file(GROUPS).await?;
    let mut metadata = parquet_metadata_async(&file, MetadataOptions::default()).await?;
    let columns = columns_of(&metadata)?;
    assert!(metadata.row_groups.len() > 1);
    let whole = read_rows(&file, &metadata, 0, metadata.num_rows).await?;
    metadata.row_groups.last_mut().unwrap().num_rows = i64::MAX;

    let view = View { path: GROUPS.into(), mtime_ms: 0.0, file: &file, metadata: &metadata };
    let rows = view.read_rows_by_index(&[1, 0], &columns[0].name).await?;

    let cells = |row: &Object| columns.iter().map(|column| serialize_cell(row.get(&column.name))).collect::<Vec<_>>();
    assert_eq!(rows.iter().map(cells).collect::<Vec<_>>(), [cells(&whole[1]), cells(&whole[0])]);
    assert_ne!(cells(&whole[0]), cells(&whole[1]));
    Ok(())
}
