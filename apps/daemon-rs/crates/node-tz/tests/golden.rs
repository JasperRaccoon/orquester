use node_tz::{Zone, names, zone_of_file};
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

/// a TZ that is a zone file's path becomes the zone's name; any other stays
#[test]
fn a_tz_that_is_a_zone_files_path_becomes_the_zones_name() {
    let dir = std::env::temp_dir().join(format!("orq-zone-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("zoneinfo/posix/Europe")).unwrap();
    std::fs::create_dir_all(dir.join("zoneinfo/Europe")).unwrap();
    for file in ["zoneinfo/Europe/Berlin", "zoneinfo/posix/Europe/Paris", "copy"] {
        std::fs::write(dir.join(file), "TZif").unwrap();
    }
    std::os::unix::fs::symlink(dir.join("zoneinfo/Europe/Berlin"), dir.join("localtime")).unwrap();
    std::fs::copy("/usr/share/zoneinfo/Asia/Tokyo", dir.join("tokyo")).unwrap();
    let at = |file: &str| dir.join(file).to_str().unwrap().to_owned();
    let named = [
        (format!(":{}", at("localtime")), Some("Europe/Berlin")),
        (at("localtime"), Some("Europe/Berlin")),
        (at("zoneinfo/posix/Europe/Paris"), Some("Europe/Paris")),
        (at("copy"), None),
        (format!(":{}", at("tokyo")), Some("Asia/Tokyo")),
        (format!(":{}", at("gone")), None),
        (":Asia/Tokyo".to_owned(), None),
        (String::new(), None),
    ]
    .map(|(tz, name)| (zone_of_file(&tz), name));
    std::fs::remove_dir_all(&dir).unwrap();
    for (found, name) in named {
        assert_eq!(found.as_deref(), name);
    }
}

/// the host's zone is its name, else its offset
#[test]
fn the_process_zone_follows_tz() {
    for (tz, winter, now, name) in golden::<Vec<(String, i32, i32, String)>>("system") {
        // Only this test reads or writes TZ.
        unsafe { std::env::set_var("TZ", &tz) };
        let zone = Zone::system();
        assert_eq!((zone.offset_seconds(0), zone.offset_seconds(1_780_000_000_000), zone.name()), (winter, now, name.as_str()), "{tz:?}");
    }
}
