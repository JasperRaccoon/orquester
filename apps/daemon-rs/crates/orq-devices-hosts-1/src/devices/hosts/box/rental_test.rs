//! Port of apps/daemon/src/devices/hosts/box/rental.test.ts.
use super::*;
use orq_api_5::api_pkg::DEFAULT_DEVICES_SETTINGS;

fn settings(edit: impl FnOnce(&mut DevicesSettings)) -> DevicesSettings {
    let mut settings = DEFAULT_DEVICES_SETTINGS.clone();
    edit(&mut settings);
    settings
}

/// Mac host rental: reads a Blacksmith runner label into size, image and price
#[test]
fn reads_a_blacksmith_runner_label() {
    let expected = DeviceHostRentalSpec {
        provider: "blacksmith".into(),
        size: "6vcpu".into(),
        size_label: "6 vCPU M4 · 24 GB".into(),
        image: Some("macos-26".into()),
        hourly_usd: Some(4.8),
        lifetime_minutes: 240,
    };
    assert_eq!(ios_rental_spec(&settings(|_| {}), &[]), expected);
    assert_eq!(ios_rental_spec(&settings(|s| s.ios.size = "12vcpu".into()), &[]).image, None);
    assert_eq!(ios_rental_spec(&settings(|s| s.ios.size = "blacksmith-12vcpu-macos-27".into()), &[]).hourly_usd, Some(9.6));
}

/// Mac host rental: takes other providers' labels and prices from their offers
#[test]
fn takes_labels_and_prices_from_offers() {
    let aws = |size: &str| {
        settings(|s| {
            s.ios.provider = "aws".into();
            s.ios.size = size.into();
        })
    };
    let offer = BoxSizeOffer {
        id: "mac2.metal".into(),
        label: "mac2.metal · 12 cores".into(),
        vcpu: 12.0,
        ram_gb: 16.0,
        disk_gb: None,
        gpu: None,
        hourly_usd: Some(0.65),
        regions: vec![],
    };
    let spec = ios_rental_spec(&aws("mac2.metal"), &[offer]);
    assert_eq!((spec.size_label.as_str(), spec.hourly_usd, spec.image), ("mac2.metal · 12 cores", Some(0.65), None));
    assert_eq!(ios_rental_spec(&aws("x"), &[]).hourly_usd, None);
}

/// Mac host rental: needs approval unless the pool's one switch is on and the monthly cap holds (spent + committed + the new host)
#[test]
fn needs_approval_unless_the_switch_is_on_and_the_cap_holds() {
    let spec = DeviceHostRentalSpec { hourly_usd: Some(4.8), lifetime_minutes: 240, ..Default::default() };
    let on = settings(|s| {
        s.pool.rent_without_asking = true;
        s.pool.monthly_cap_usd = 100.0;
    });
    let spent = |month_usd| DeviceHostSpend { month_usd, ..Default::default() };
    assert!(rental_needs_approval(&settings(|_| {}), &spec, &spent(0.0)));
    // The superseded Mac switch alone approves nothing.
    assert!(rental_needs_approval(&settings(|s| s.ios.rent_without_asking = true), &spec, &spent(0.0)));
    assert!(!rental_needs_approval(&on, &spec, &spent(0.0)));
    // 80.81 + 19.2 > 100.
    assert!(rental_needs_approval(&on, &spec, &spent(80.81)));
    assert!(!rental_needs_approval(&on, &spec, &spent(80.8)));
    // Committed cost of running hosts counts: 40 spent + 41 committed + 19.2 > 100.
    let spend = |committed_usd| DeviceHostSpend { today_usd: 0.0, month_usd: 40.0, committed_usd };
    assert!(rental_needs_approval(&on, &spec, &spend(41.0)));
    assert!(!rental_needs_approval(&on, &spec, &spend(40.0)));
    assert!(rental_needs_approval(&on, &DeviceHostRentalSpec { hourly_usd: None, ..spec }, &spent(0.0)));
}

/// Mac host rental: spend: device-host boxes today, this month, and committed until their deadline
#[test]
fn spend_today_this_month_and_committed() {
    let now = date::parse_ms("2026-10-27T12:00:00.000Z").unwrap();
    let base = StoredBox {
        id: "x".into(),
        purpose: "device-host".into(),
        state: "ready".into(),
        hourly_usd: Some(Some(2.0)),
        created_at: "2026-10-27T10:00:00.000Z".into(),
        ..Default::default()
    };
    let at = |text: &str| Some(Some(text.to_owned()));
    let records = [
        // Up 2 h today, 2 h left: $4 spent, $4 committed.
        StoredBox { deadline_at: at("2026-10-27T14:00:00.000Z"), ..base.clone() },
        // Ran yesterday 22:00 → today 01:00 (gone): $6 this month, $2 today, nothing committed.
        StoredBox {
            id: "y".into(),
            state: "destroyed".into(),
            provider_ref: Some([("runId".to_owned(), 1.into())].into_iter().collect()),
            created_at: "2026-10-26T22:00:00.000Z".into(),
            destroyed_at: at("2026-10-27T01:00:00.000Z"),
            deadline_at: at("2026-10-27T20:00:00.000Z"),
            ..base.clone()
        },
        // Not a device host.
        StoredBox { id: "z".into(), purpose: "chat".into(), deadline_at: at("2026-10-27T20:00:00.000Z"), ..base },
    ];
    let spend = device_host_spend(&records.map(Rc::new), now);
    assert_eq!([spend.today_usd, spend.month_usd, spend.committed_usd].map(|usd| num::round(usd * 100.0) / 100.0), [6.0, 10.0, 4.0]);
}
