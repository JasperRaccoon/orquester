use node_tz::{Zone, names};
use std::collections::HashMap;

fn golden<T: serde::de::DeserializeOwned>(name: &str) -> T {
    let path = format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn offsets_of_every_zone_match_node() {
    let zones: HashMap<String, Vec<(i64, i32)>> = golden("offsets");
    for (name, samples) in zones {
        let zone = Zone::find(&name).unwrap();
        for (t, offset) in samples {
            assert_eq!(zone.offset_seconds(t * 1000), offset, "{name} at {t}");
        }
    }
}

#[test]
fn names_resolve_as_in_node() {
    for (name, canonical) in golden::<Vec<(String, Option<String>)>>("names") {
        assert_eq!(Zone::find(&name).map(|z| z.name().to_string()), canonical, "{name:?}");
    }
    for (name, canonical) in names() {
        assert_eq!(Zone::find(&name.to_lowercase()).unwrap().name(), canonical);
    }
}

#[test]
fn local_times_resolve_as_new_date_does() {
    let zones: HashMap<String, Vec<(i64, i64)>> = golden("local");
    for (name, rows) in zones {
        let zone = Zone::find(&name).unwrap();
        for (local, utc) in rows {
            assert_eq!(zone.from_local_ms(local), utc, "{name} {local}");
        }
    }
}

/// Among them "a TZ that is a zone file's path becomes the zone's name; any other stays".
#[test]
fn the_process_zone_follows_tz() {
    for (tz, winter, now) in golden::<Vec<(String, i32, i32)>>("system") {
        // Only this test reads or writes TZ.
        unsafe { std::env::set_var("TZ", &tz) };
        let zone = Zone::system();
        assert_eq!((zone.offset_seconds(0), zone.offset_seconds(1_780_000_000_000)), (winter, now), "{tz:?}");
    }
}
