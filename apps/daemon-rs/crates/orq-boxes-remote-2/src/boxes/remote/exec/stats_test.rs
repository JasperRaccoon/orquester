//! Port of apps/daemon/src/boxes/remote/exec/stats.test.ts
use super::*;
use fastify::Inject;
use orq_api_5::api_pkg::box_routes;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::exec::testing::{box_record, fake_boxes};

/// "GET boxRoutes.stats answers the box's sys.stats, 409 while away, 404 for an unknown box"
#[rt::test]
async fn get_box_stats_answers_sys_stats_409_while_away_404_for_an_unknown_box() {
    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some("box-1".into()), ..Default::default() });
    let boxes = fake_boxes();
    boxes.add(box_record("box-1", |_| {}), Some(connection.clone()));
    let app = Fastify::default();
    register_box_stats_route(&app, BoxStatsRouteDeps { registry: boxes.registry.clone(), hub: boxes.hub.clone() });

    let ok = app.inject(Inject::get(box_routes::stats("box-1"))).await.unwrap();
    assert_eq!(ok.status_code, 200);
    let stats = ok.json().unwrap();
    assert!(stats["memTotalBytes"].as_i64().unwrap() > 0);
    assert!(stats["cpuPercent"].is_number());

    connection.set_connected(false);
    let away = app.inject(Inject::get(box_routes::stats("box-1"))).await.unwrap();
    assert_eq!(away.status_code, 409);
    assert_eq!(away.json().unwrap()["code"], "BOX_NOT_READY");

    let missing = app.inject(Inject::get(box_routes::stats("nope"))).await.unwrap();
    assert_eq!(missing.status_code, 404);
    app.close().await.unwrap();
}

/// Not in the TS suite: TS answers what the box said, whatever a newer or older `orq-agent` reports.
#[rt::test]
async fn the_boxs_answer_goes_through_as_it_is() {
    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some("box-1".into()), ..Default::default() });
    connection.request.replace(Rc::new(|_, _, _| Box::pin(async { Ok(json!({ "gpuPercent": 3, "cpuPercent": null, "memTotalBytes": "many" })) })));
    let boxes = fake_boxes();
    boxes.add(box_record("box-1", |_| {}), Some(connection.clone()));
    let app = Fastify::default();
    register_box_stats_route(&app, BoxStatsRouteDeps { registry: boxes.registry.clone(), hub: boxes.hub.clone() });
    let answer = app.inject(Inject::get(box_routes::stats("box-1"))).await.unwrap();
    assert_eq!(answer.status_code, 200);
    assert_eq!(answer.body(), r#"{"gpuPercent":3,"cpuPercent":null,"memTotalBytes":"many"}"#);
    app.close().await.unwrap();
}
