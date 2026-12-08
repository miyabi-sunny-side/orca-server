use axum::{Json, Router, routing::get};
use rmcp::{
    RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService,
    transport::StreamableHttpClientTransport,
};
use serde_json::{Value, json};

type Client = RunningService<RoleClient, ()>;
struct Server {
    base: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn serve(app: Router) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback port is bindable");
    let base = format!(
        "http://{}",
        listener.local_addr().expect("listener has a local address")
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("test server runs until aborted");
    });
    Server { base, task }
}
async fn call(client: &Client, name: &str, args: Value, error: bool) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new(name.to_owned()).with_arguments(
                args.as_object()
                    .expect("tool arguments are a JSON object")
                    .clone(),
            ),
        )
        .await
        .expect("MCP tool call completes");
    assert_eq!(
        result.is_error.unwrap_or(false),
        error,
        "{name}: {result:?}"
    );
    result
        .structured_content
        .expect("tool result has structured content")
}
async fn read(base: &str, path: &str) -> Value {
    let response = reqwest::get(format!("{base}{path}"))
        .await
        .expect("GET request reaches the server");
    assert!(
        response.status().is_success(),
        "GET {path} returned {}",
        response.status()
    );
    serde_json::from_str(&response.text().await.expect("response body is readable"))
        .expect("response body is JSON")
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Keep the observed create/read/update/failure sequence together.
async fn client_saves_references_and_shares_the_rest_validation() {
    let source = serve(Router::new().route(
        "/api/models",
        get(|| async { Json(json!(["Gridfinity/10mm.stl"])) }),
    ))
    .await;
    let root = tempfile::tempdir().unwrap();
    let store = orca_server::plates::Store::open(root.path()).unwrap();
    let scad = orca_server::scad::Source::new(&source.base).unwrap();
    let api = orca_server::registry::router(root.path(), store, None, Some(scad)).unwrap();
    let server = serve(orca_server::with_mcp(api)).await;
    let client = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "{}/mcp",
            server.base
        )))
        .await
        .unwrap();
    assert_eq!(
        read(&server.base, "/api/default-settings").await["reason"],
        "printer"
    );
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|tool| tool.name == "plate_save"));
    assert!(
        client
            .call_tool(CallToolRequestParams::new("print_start"))
            .await
            .is_err()
    );
    assert_eq!(
        call(&client, "scad_models", json!({"q":"grid10"}), false).await["data"],
        json!(["Gridfinity/10mm.stl"])
    );
    let mut edit = json!({"name":"Gridfinity ×10","models":[{"name":"Gridfinity/10mm.stl","source":"Gridfinity/10mm.stl","quantity":10}]});
    let saved = call(&client, "plate_save", json!({"plate":edit}), false).await;
    let id = saved["data"]["id"].as_str().unwrap();
    assert_eq!(saved["ui_path"], format!("/plates/{id}"));
    let path = format!("/api/plates/{id}");
    let rest = read(&server.base, &path).await;
    assert_eq!(rest, saved["data"]);
    assert_eq!(rest["models"][0]["quantity"], 10);
    assert!(rest["conditions"]["filament_id"].is_null());
    // The printer owns the machine, process and bed; naming them is an input error.
    for key in [
        "required_machine_profile_key",
        "process_profile_key",
        "bed_type",
    ] {
        assert!(rest["conditions"].get(key).is_none());
        let mut invalid = edit.clone();
        invalid["conditions"] = json!({key: "Textured PEI Plate"});
        let rejected = client
            .call_tool(
                CallToolRequestParams::new("plate_save")
                    .with_arguments(json!({"plate":invalid}).as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true), "{key}");
    }
    assert_eq!(rest["conditions"]["sparse_infill_pattern"], "adaptivecubic");
    assert_eq!(rest["conditions"]["sparse_infill_density"], 15.0);
    assert_eq!(rest["conditions"]["wall_loops"], 2);
    assert_eq!(
        call(&client, "plate_get", json!({"id":id}), false).await["data"],
        rest
    );
    assert_eq!(
        call(&client, "plate_list", json!({"q":"Gridfinity"}), false).await["data"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Archiving hides a plate from the MCP list like the web list; reading by ID still works.
    let archive = format!("{}/api/plates/{id}/archive", server.base);
    let http = reqwest::Client::new();
    assert_eq!(http.put(&archive).send().await.unwrap().status(), 204);
    assert_eq!(
        call(&client, "plate_list", json!({"q":"Gridfinity"}), false).await["data"],
        json!([])
    );
    assert_eq!(
        call(&client, "plate_get", json!({"id":id}), false).await["data"],
        rest
    );
    assert_eq!(http.delete(&archive).send().await.unwrap().status(), 204);
    assert_eq!(
        call(&client, "plate_slice_get", json!({"id":id}), false).await["data"],
        json!({"printers":[]})
    );
    call(&client, "plate_slice_retry", json!({"id":id}), false).await;
    edit["version"] = rest["version"].clone();
    edit["models"] = rest["models"].clone();
    edit["name"] = json!("Ten saved bins");
    let updated =
        call(&client, "plate_save", json!({"id":id,"plate":edit}), false).await["data"].clone();
    assert_eq!(updated["name"], "Ten saved bins");
    let stale = call(&client, "plate_save", json!({"id":id,"plate":edit}), true).await;
    assert_eq!(stale["status"], 409);
    edit["version"] = updated["version"].clone();
    edit["models"][0]["source"] = json!("missing.stl");
    assert_eq!(
        call(&client, "plate_save", json!({"id":id,"plate":edit}), true).await["status"],
        400
    );
    edit["models"] = updated["models"].clone();
    edit["conditions"] = json!({"filament_id":"unknown"});
    assert_eq!(
        call(&client, "plate_save", json!({"id":id,"plate":edit}), true).await["status"],
        404
    );
    assert_eq!(read(&server.base, &path).await, updated);
    for id in ["..", "../queue", "/api/queue?printer_id=p1"] {
        call(&client, "plate_get", json!({"id":id}), true).await;
    }
    let bad = client
        .call_tool(
            CallToolRequestParams::new("plate_get")
                .with_arguments(json!({"id":id,"start":true}).as_object().unwrap().clone()),
        )
        .await;
    assert!(bad.is_err() || bad.unwrap().is_error == Some(true));
    let cross = reqwest::Client::new()
        .post(format!("{}/mcp", server.base))
        .header("origin", "http://unrelated.test")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), 403);
    let product=call(&client,"filament_product_save",json!({"data":{"name":"PLA Matte","vendor":"Bambu Lab","material":"PLA","bambu_filament_id":"GFA01"}}),false).await["data"].clone();
    let pid = product["id"].as_str().unwrap();
    let color = call(
        &client,
        "filament_color_save",
        json!({"product_id":pid,"data":{"name":"Yellow","color":"FFFF00FF"}}),
        false,
    )
    .await["data"]
        .clone();
    assert_eq!(
        read(&server.base, &format!("/api/filament-products/{pid}")).await["colors"],
        json!([color])
    );
    assert!(
        call(&client, "plate_options", json!({}), false).await["data"]["machines"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        call(
            &client,
            "plate_options",
            json!({"machine":"unregistered"}),
            true
        )
        .await["status"],
        409
    );
    assert_eq!(read(&server.base, "/api/queue").await["waiting"], json!([]));
    client.cancel().await.unwrap();
}

#[test]
#[allow(clippy::too_many_lines)] // One client follows shared settings through both AMS slots.
fn shared_materials_ams_and_admission() {
    let mut rig = crate::common::Rig::new("mcp-materials");
    rig.launch();
    rig.seed();
    let base = rig.base.clone();
    tokio::runtime::Runtime::new().unwrap().block_on(async {

    assert!(base.starts_with("http://127.0.0.1:"));
    let client = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "{base}/mcp"
        )))
        .await
        .unwrap();
    let machine = "Bambu Lab P1S 0.4 nozzle";
    let process = "0.20mm Standard @BBL X1C";
    let profile = "Generic PLA High Speed @BBL X1C";
    let printers = call(&client, "printers", json!({}), false).await["data"].clone();
    assert_eq!(printers[0]["id"], "p1");
    assert_eq!(
        call(&client, "plate_options", json!({}), false).await["data"]["machines"],
        json!([machine])
    );
    let options = call(&client, "plate_options", json!({"machine":machine}), false).await;
    assert!(
        options["data"]["profiles"]["processes"]
            .as_array()
            .unwrap()
            .contains(&json!(process))
    );
    assert_eq!(
        call(
            &client,
            "plate_options",
            json!({"machine":"Bambu Lab A1 mini 0.2 nozzle"}),
            true
        )
        .await["status"],
        409
    );
    let mut data = json!({"name":"MCP PLA Matte","vendor":"Bambu Lab","material":"PLA","bambu_filament_id":"GFA01"});
    let product = call(
        &client,
        "filament_product_save",
        json!({"data":data}),
        false,
    )
    .await["data"]
        .clone();
    let pid = product["id"].as_str().unwrap();
    data["name"] = json!("MCP shared PLA");
    call(
        &client,
        "filament_product_save",
        json!({"id":pid,"data":data}),
        false,
    )
    .await;
    let choices = call(
        &client,
        "filament_profiles",
        json!({"product_id":pid,"machine":machine}),
        false,
    )
    .await["data"]
        .clone();
    assert!(
        choices
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["key"] == profile)
    );
    let mut setting = json!({"machine_profile_key":machine,"base_profile_key":profile,"overrides_json":{"nozzle_temperature":215}});
    let common = call(
        &client,
        "filament_setting_save",
        json!({"product_id":pid,"data":setting}),
        false,
    )
    .await["data"]
        .clone();
    let yellow = call(
        &client,
        "filament_color_save",
        json!({"product_id":pid,"data":{"name":"Yellow","color":"FFFF00FF"}}),
        false,
    )
    .await["data"]
        .clone();
    let black = call(
        &client,
        "filament_color_save",
        json!({"product_id":pid,"data":{"name":"Black","color":"000000FF"}}),
        false,
    )
    .await["data"]
        .clone();
    call(
        &client,
        "filament_color_save",
        json!({"product_id":pid,"id":yellow["id"],"data":{"name":"MCP Yellow","color":"FFFF00FF"}}),
        false,
    )
    .await;
    setting["overrides_json"]["nozzle_temperature"] = json!(218);
    call(
        &client,
        "filament_setting_save",
        json!({"product_id":pid,"id":common["id"],"data":setting}),
        false,
    )
    .await;
    setting["overrides_json"]["nozzle_temperature"] = json!(999);
    assert_eq!(
        call(
            &client,
            "filament_setting_save",
            json!({"product_id":pid,"id":common["id"],"data":setting}),
            true
        )
        .await["status"],
        400
    );
    for color in [&yellow, &black] {
        let material = read(
            &base,
            &format!("/api/filaments/{}", color["id"].as_str().unwrap()),
        )
        .await;
        assert_eq!(
            material["settings"][0]["resolved"]["nozzle_temperature"],
            "218"
        );
        assert_eq!(material["settings"][0]["id"], common["id"]);
    }
    assert_eq!(
        call(&client, "filament_product", json!({"id":pid}), false).await["data"],
        read(&base, &format!("/api/filament-products/{pid}")).await
    );
    assert!(
        call(&client, "filament_products", json!({}), false).await["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == pid)
    );
    assert_eq!(
        call(
            &client,
            "filaments_search",
            json!({"q":"MCP Yellow"}),
            false
        )
        .await["data"][0]["id"],
        yellow["id"]
    );
    let mut edit = json!({"name":"MCP Gridfinity ×2","models":[{"name":"parts/cube.stl","source":"parts/cube.stl","quantity":2}]});
    let mut plate = call(&client, "plate_save", json!({"plate":edit}), false).await["data"].clone();
    let plate_id = plate["id"].clone();
    let admission = json!({"printer_id":"p1","plate_id":plate_id});
    assert_eq!(
        call(&client, "plate_admission", admission.clone(), false).await["data"]["allowed"],
        true
    );
    assert_eq!(
        plate["conditions"],
        read(&base, "/api/default-settings").await["conditions"]
    );
    edit["version"] = plate["version"].clone();
    edit["conditions"] = json!({"filament_id":yellow["id"]});
    plate = call(
        &client,
        "plate_save",
        json!({"id":plate_id,"plate":edit}),
        false,
    )
    .await["data"]
        .clone();
    assert_eq!(
        call(&client, "plate_admission", admission.clone(), false).await["data"]["allowed"],
        false
    );
    let inventory =
        call(&client, "ams_get", json!({"printer_id":"p1"}), false).await["data"].clone();
    for slot in inventory["slots"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["reported"]["present"] == true)
    {
        let args = json!({"printer_id":"p1","slot_id":slot["id"],"revision":slot["revision"],"filament_id":yellow["id"]});
        call(&client, "ams_assign", args.clone(), false).await;
        assert_eq!(call(&client, "ams_assign", args, true).await["status"], 409);
    }
    let inventory =
        call(&client, "ams_get", json!({"printer_id":"p1"}), false).await["data"].clone();
    assert_eq!(inventory, read(&base, "/api/printers/p1/ams").await);
    let resolved = call(
        &client,
        "ams_resolve",
        json!({"printer_id":"p1","filament_id":yellow["id"]}),
        false,
    )
    .await["data"]
        .clone();
    let mut order: Vec<_> = resolved["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| json!({"id":s["id"],"revision":s["revision"]}))
        .collect();
    assert_eq!(order.len(), 2);
    order.reverse();
    let priority = json!({"printer_id":"p1","priority":{"filament_id":yellow["id"],"order":order}});
    call(&client, "ams_prioritize", priority.clone(), false).await;
    assert_eq!(
        call(&client, "ams_prioritize", priority, true).await["status"],
        409
    );
    let resolved = call(
        &client,
        "ams_resolve",
        json!({"printer_id":"p1","filament_id":yellow["id"]}),
        false,
    )
    .await["data"]
        .clone();
    assert_eq!(resolved["preferred_slot"]["id"], order[0]["id"]);
    let accepted = call(&client, "plate_admission", admission, false).await["data"].clone();
    assert_eq!(accepted["allowed"], true);
    assert_eq!(accepted["plate_version"], plate["version"]);
    let slot = &resolved["candidates"][0];
    let missing = client
        .call_tool(
            CallToolRequestParams::new("ams_assign").with_arguments(
                json!({"printer_id":"p1","slot_id":slot["id"],"revision":slot["revision"]})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await;
    assert!(missing.is_err() || missing.unwrap().is_error == Some(true));
    assert_eq!(call(&client,"ams_assign",json!({"printer_id":"p1","slot_id":slot["id"],"revision":slot["revision"],"filament_id":"unknown"}),true).await["status"],404);
    call(&client,"ams_assign",json!({"printer_id":"p1","slot_id":slot["id"],"revision":slot["revision"],"filament_id":null}),false).await;
    let rest = read(&base, "/api/printers/p1/ams").await;
    assert!(
        rest["slots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == slot["id"])
            .unwrap()["filament_id"]
            .is_null()
    );
    assert_eq!(
        read(&base, "/api/queue?printer_id=p1").await["waiting"],
        json!([])
    );
    client.cancel().await.unwrap();
    });
    assert!(rig.broker.prints().is_empty() && rig.ftp.uploads().is_empty());
}

#[test]
fn creation_defaults_match_rest() {
    check_creation_defaults(false);
    check_creation_defaults(true);
}
fn check_creation_defaults(custom: bool) {
    let mut rig = crate::common::Rig::new("mcp-defaults");
    rig.launch();
    rig.seed();
    if custom {
        rig.put("/api/default-settings",&json!({"default_printer_id":"p1","sparse_infill_pattern":"gyroid","sparse_infill_density":22.5,"wall_loops":4}),204);
    }
    let base = rig.base.clone();
    tokio::runtime::Runtime::new().expect("tokio runtime starts").block_on(async {

    assert!(base.starts_with("http://127.0.0.1:"), "server listens on loopback: {base}");
    let client = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "{base}/mcp"
        )))
        .await
        .expect("MCP client connects");
    let defaults = read(&base, "/api/default-settings").await["conditions"].clone();
    assert!(
        defaults.as_object().expect("default conditions are a JSON object").iter().all(|(key, value)| {
            if key == "support_interface_filament_id" {
                value.is_null()
            } else {
                !value.is_null()
            }
        }),
        "every default condition except support_interface_filament_id is set: {defaults}"
    );
    let mut edit = json!({"name":"MCP defaults","models":[{"name":"parts/cube.stl","source":"parts/cube.stl","quantity":1}]});
    for nulls in [false, true] {
        if nulls {
            edit["conditions"] = json!({"filament_id":null});
        }
        let plate = call(&client, "plate_save", json!({"plate":edit}), false).await["data"].clone();
        assert_eq!(plate["conditions"], defaults, "a saved plate takes the default conditions");
        let id = plate["id"].as_str().expect("saved plate has a string id");
        assert_eq!(read(&base, &format!("/api/plates/{id}")).await, plate, "the API returns the plate MCP saved");
        let mut update = edit.clone();
        update["version"] = plate["version"].clone();
        update["models"] = plate["models"].clone();
        let cleared = call(
            &client,
            "plate_save",
            json!({"id":id,"plate":update}),
            false,
        )
        .await["data"]
            .clone();
        assert!(
            cleared["conditions"]
                .as_object()
                .expect("conditions are a JSON object")
                .iter()
                .all(
                    |(key, value)| if matches!(key.as_str(), "brim_enabled" | "support_enabled") {
                        value == false
                    } else if key == "start_options" {
                        value["timelapse"] == true
                    } else {
                        value.is_null()
                    }
                ),
            "the update keeps only the fixed condition defaults: {cleared}"
        );
    }
    edit["conditions"] =
        json!({"sparse_infill_pattern":"gyroid","sparse_infill_density":0,"wall_loops":4});
    let explicit = call(&client, "plate_save", json!({"plate":edit}), false).await["data"].clone();
    assert_eq!(explicit["conditions"]["sparse_infill_pattern"], "gyroid", "explicit infill pattern is kept");
    assert_eq!(explicit["conditions"]["sparse_infill_density"], 0.0, "explicit zero infill density is kept");
    assert_eq!(explicit["conditions"]["wall_loops"], 4, "explicit wall loops are kept");
    assert_eq!(explicit["conditions"]["brim_enabled"], false, "brim defaults to disabled");
    let id = explicit["id"].as_str().expect("saved plate has a string id");
    let mut current = explicit.clone();
    for enabled in [true, false] {
        let mut update = current.clone();
        update.as_object_mut().expect("plate is a JSON object").remove("id");
        update["conditions"]["brim_enabled"] = json!(enabled);
        current = call(
            &client,
            "plate_save",
            json!({"id":id,"plate":update}),
            false,
        )
        .await["data"]
            .clone();
        assert_eq!(current["conditions"]["brim_enabled"], enabled, "brim toggle is saved");
        assert_eq!(read(&base, &format!("/api/plates/{id}")).await, current, "the API returns the plate MCP updated");
        assert_eq!(current["models"], explicit["models"], "toggling brim keeps the models");
        assert_eq!(current["conditions"]["wall_loops"], 4, "toggling brim keeps wall loops");
    }
    client.cancel().await.expect("MCP client shuts down");
    });
    assert!(
        rig.broker.prints().is_empty() && rig.ftp.uploads().is_empty(),
        "saving plates must not print or upload"
    );
}

async fn wait_value(base: &str, path: &str, pointer: &str, expected: Value) {
    for _ in 0..1500 {
        if read(base, path).await.pointer(pointer) == Some(&expected) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{path}{pointer} did not become {expected}");
}
async fn control(base: &str, value: Value) {
    assert!(
        reqwest::Client::new()
            .post(base)
            .json(&value)
            .send()
            .await
            .expect("control request reaches the server")
            .status()
            .is_success(),
        "control request to {base} failed"
    );
}
fn continuation(q: &Value) -> Value {
    json!({"printer_id":"p1","epoch":q["epoch"],"generation":q["generation"],"request_id":q["request_id"],
        "next_job":q["waiting"][0]["id"],"removed_job":q["current"]["id"]})
}

#[test]
fn stopped_queue_retry_shares_rest_guards_and_replay_detection() {
    let mut rig = crate::common::Rig::new("mcp-retry");
    rig.launch();
    rig.seed();
    let job = rig.add(3);
    let next = rig.add(3);
    rig.next(&job, 200);
    crate::common::until(|| rig.broker.prints().len() == 1, 12);
    rig.report("RUNNING");
    rig.phase("printing");
    rig.report("FAILED");
    rig.phase("needs_attention");
    rig.edit_conditions(&json!({"sparse_infill_density":25}));
    let controller = rig.control();
    let base = rig.base.clone();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let client = ().serve(StreamableHttpClientTransport::from_uri(format!("{base}/mcp"))).await.unwrap();
        let q = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        assert_eq!(q["allowed"]["retry"], true);
        let args = json!({"printer_id":"p1", "epoch":q["epoch"], "generation":q["generation"], "request_id":q["request_id"], "expected_job":q["current"]["id"]});
        let mut wrong = args.clone(); wrong["expected_job"] = json!("another-job");
        assert_eq!(call(&client, "queue_retry", wrong, true).await["status"], 409);
        let mut stale = args.clone(); stale["epoch"] = json!("old-epoch");
        assert_eq!(call(&client, "queue_retry", stale, true).await["status"], 409);
        let mut stale = args.clone(); stale["generation"] = json!(q["generation"].as_i64().unwrap() - 1);
        assert_eq!(call(&client, "queue_retry", stale, true).await["status"], 409);
        let (one, two) = tokio::join!(call(&client, "queue_retry", args.clone(), false), call(&client, "queue_retry", args.clone(), false));
        assert_eq!(one["data"]["current"]["id"], q["current"]["id"]);
        assert_eq!(two["data"]["current"]["attempt_id"], one["data"]["current"]["attempt_id"]);
        assert_ne!(one["data"]["current"]["attempt_id"], q["current"]["attempt_id"]);
        wait_value(&controller.base, "", "/count", json!(2)).await;
        call(&client, "queue_retry", args, false).await;
        assert_eq!(read(&controller.base, "").await["count"], 2);
        control(&controller.base, json!({"state":"RUNNING"})).await;
        wait_value(&base, "/api/queue", "/current/state", json!("printing")).await;
        let current = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        let busy = json!({"printer_id":"p1", "epoch":current["epoch"], "generation":current["generation"], "request_id":current["request_id"], "expected_job":current["current"]["id"]});
        assert_eq!(call(&client, "queue_retry", busy, true).await["status"], 409);
        assert_eq!(read(&controller.base, "").await["count"], 2);
        control(&controller.base, json!({"state":"FAILED"})).await;
        wait_value(&base, "/api/queue", "/current/state", json!("needs_attention")).await;
        let stopped = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        let mut discard = continuation(&stopped);
        discard["next_job"] = Value::Null;
        call(&client, "queue_continue", discard.clone(), false).await;
        call(&client, "queue_continue", discard, false).await;
        let q = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        assert!(q["current"].is_null());
        assert_eq!(q["allowed"]["next"], true);
        let args = continuation(&q);
        call(&client, "queue_continue", args.clone(), false).await;
        wait_value(&controller.base, "", "/count", json!(3)).await;
        call(&client, "queue_continue", args, false).await;
        assert_eq!(read(&controller.base, "").await["count"], 3);
        assert_eq!(read(&base, "/api/queue").await["current"]["id"], next["id"]);
        client.cancel().await.unwrap();
    });
    assert_eq!(
        rig.traces().last().unwrap()["profiles"]["process"]["sparse_infill_density"],
        "25%"
    );
}
#[test]
fn power_cycled_stop_is_retried_once_through_mcp() {
    let mut rig = crate::common::Rig::new("mcp-power-cycle");
    rig.launch();
    rig.seed();
    rig.add(3);
    let job = rig.queue()["waiting"][0].clone();
    rig.next(&job, 200);
    crate::common::until(|| rig.broker.prints().len() == 1, 12);
    rig.report("RUNNING");
    rig.phase("printing");
    rig.report("FAILED");
    rig.phase("needs_attention");
    let requests = rig.broker.requests().len();
    rig.broker.action(crate::common::peers::Action::Disconnect);
    crate::common::until(|| rig.broker.requests().len() > requests, 20);
    let mut idle = rig.full.clone();
    idle["print"]["subtask_name"] = json!("");
    idle["print"]["gcode_file"] = json!("");
    rig.broker.send(&idle);
    crate::common::until(|| rig.queue()["allowed"]["retry"] == true, 12);
    let base = rig.base.clone();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let client = ().serve(StreamableHttpClientTransport::from_uri(format!("{base}/mcp"))).await.unwrap();
        let q = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        assert!(q["recovery"]["retry_reason"].is_null());
        let args = json!({"printer_id":"p1", "epoch":q["epoch"], "generation":q["generation"], "request_id":q["request_id"], "expected_job":q["current"]["id"]});
        call(&client, "queue_retry", args.clone(), false).await;
        call(&client, "queue_retry", args, false).await;
        client.cancel().await.unwrap();
    });
    crate::common::until(|| rig.broker.prints().len() == 2, 12);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(rig.broker.prints().len(), 2);
}
#[test]
#[allow(clippy::too_many_lines)] // Observe one complete two-print cycle and its rejected/replayed requests.
fn queue_continuation() {
    let mut rig = crate::common::Rig::new("mcp-queue");
    rig.launch();
    rig.seed();
    let first = rig.add(3);
    let second = rig.add(0);
    rig.ready(&first);
    rig.ready(&second);
    let controller = rig.control();
    let peer = controller.base.clone();
    let base = rig.base.clone();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let client = ()
            .serve(StreamableHttpClientTransport::from_uri(format!(
                "{base}/mcp"
            )))
            .await
            .unwrap();
        let q = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        let rest = read(&base, "/api/queue?printer_id=p1").await;
        assert_eq!(q["waiting"], rest["waiting"]);
        assert_eq!(q["generation"], rest["generation"]);
        let mut empty = continuation(&q);
        empty["next_job"] = Value::Null;
        assert_eq!(
            call(&client, "queue_continue", empty, true).await["status"],
            400
        );
        let mut missing = continuation(&q);
        missing.as_object_mut().unwrap().remove("removed_job");
        let invalid = client
            .call_tool(
                CallToolRequestParams::new("queue_continue")
                    .with_arguments(missing.as_object().unwrap().clone()),
            )
            .await;
        assert!(invalid.is_err() || invalid.unwrap().is_error == Some(true));
        assert_eq!(
            call(
                &client,
                "queue_get",
                json!({"printer_id":"not-a-printer"}),
                true
            )
            .await["status"],
            404
        );
        // No command is authorized while disconnected or before a fresh report.
        control(&peer, json!({"disconnect":true})).await;
        wait_value(&base, "/api/queue", "/printer/ready_to_print", json!(false)).await;
        assert_eq!(
            call(&client, "queue_continue", continuation(&q), true).await["status"],
            409
        );
        assert_eq!(read(&peer, "").await["count"], 0);
        wait_value(
            &base,
            "/api/queue",
            "/printer/connection",
            json!("synchronizing"),
        )
        .await;
        assert_eq!(
            call(&client, "queue_continue", continuation(&q), true).await["status"],
            409
        );
        control(&peer, json!({})).await;
        wait_value(&base, "/api/queue", "/allowed/next", json!(true)).await;
        let q = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        let first = continuation(&q);
        let (a, b) = tokio::join!(
            call(&client, "queue_continue", first.clone(), false),
            call(&client, "queue_continue", first.clone(), false)
        );
        assert_eq!(a["data"]["current"]["id"], q["waiting"][0]["id"]);
        assert_eq!(b["data"]["current"]["id"], q["waiting"][0]["id"]);
        wait_value(&peer, "", "/count", json!(1)).await;
        call(&client, "queue_continue", first.clone(), false).await;
        assert_eq!(read(&peer, "").await["count"], 1);
        control(&peer, json!({"state":"RUNNING"})).await;
        wait_value(&base, "/api/queue", "/current/state", json!("printing")).await;
        control(&peer, json!({"state":"FINISH"})).await;
        wait_value(
            &base,
            "/api/queue",
            "/current/state",
            json!("awaiting_removal"),
        )
        .await;
        assert_eq!(read(&peer, "").await["count"], 1);
        let q = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        for key in ["next_job", "removed_job", "epoch"] {
            let mut wrong = continuation(&q);
            wrong[key] = json!("stale-target");
            assert_eq!(
                call(&client, "queue_continue", wrong, true).await["status"],
                409
            );
        }
        let mut stale = continuation(&q);
        stale["generation"] = json!(-1);
        assert_eq!(
            call(&client, "queue_continue", stale, true).await["status"],
            409
        );
        // A held head must not complete the old job or start another material.
        let inventory = read(&base, "/api/printers/p1/ams").await;
        let slot = inventory["slots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["slot_index"] == 0)
            .unwrap();
        let path = format!(
            "{base}/api/printers/p1/ams/{}",
            slot["id"].as_str().unwrap()
        );
        let http = reqwest::Client::new();
        assert_eq!(
            http.put(&path)
                .json(&json!({"revision":slot["revision"],"filament_id":null}))
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        let held =
            call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        assert!(!held["waiting"][0]["hold_reason"].is_null());
        assert_eq!(
            call(&client, "queue_continue", continuation(&held), true).await["status"],
            409
        );
        assert_eq!(
            read(&base, "/api/queue").await["current"]["id"],
            q["current"]["id"]
        );
        assert_eq!(read(&peer, "").await["count"], 1);
        let inventory = read(&base, "/api/printers/p1/ams").await;
        let current_slot = inventory["slots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == slot["id"])
            .unwrap();
        assert_eq!(
            http.put(&path)
                .json(
                    &json!({"revision":current_slot["revision"],"filament_id":slot["filament_id"]})
                )
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        let q = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        call(&client, "queue_continue", continuation(&q), false).await;
        wait_value(&peer, "", "/count", json!(2)).await;
        assert_eq!(
            read(&peer, "").await["prints"][1]["ams_mapping"],
            json!([0])
        );
        // An old accepted request cannot switch the now-current job back.
        assert_eq!(
            call(&client, "queue_continue", first, true).await["status"],
            409
        );
        control(&peer, json!({"state":"RUNNING"})).await;
        wait_value(&base, "/api/queue", "/current/state", json!("printing")).await;
        control(&peer, json!({"state":"FINISH"})).await;
        wait_value(
            &base,
            "/api/queue",
            "/current/state",
            json!("awaiting_removal"),
        )
        .await;
        let q = call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
        assert_eq!(q["waiting"], json!([]));
        let finish = continuation(&q);
        assert!(
            call(&client, "queue_continue", finish.clone(), false).await["data"]["current"]
                .is_null()
        );
        assert!(call(&client, "queue_continue", finish, false).await["data"]["current"].is_null());
        assert_eq!(read(&peer, "").await["count"], 2);
        client.cancel().await.unwrap();
    });
    assert_eq!(rig.broker.prints().len(), 2);
    assert_eq!(rig.ftp.uploads().len(), 2);
    assert!(rig.queue()["current"].is_null());
    assert_eq!(rig.queue()["waiting"], json!([]));
}

#[test]
fn support_plate_conditions() {
    let mut rig = crate::common::Rig::new("mcp-support");
    rig.launch();
    rig.seed();
    let id = crate::common::id(&rig.plate).to_owned();
    let interface = crate::common::id(&rig.materials[1]).to_owned();
    let base = rig.base.clone();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let client = ()
            .serve(StreamableHttpClientTransport::from_uri(format!(
                "{base}/mcp"
            )))
            .await
            .unwrap();
        for enabled in [false, true] {
            let mut plate = read(&base, &format!("/api/plates/{id}")).await;
            plate.as_object_mut().unwrap().remove("id");
            plate["conditions"]["support_enabled"] = json!(enabled);
            plate["conditions"]["support_interface_filament_id"] = json!(interface);
            let saved =
                call(&client, "plate_save", json!({"id":id,"plate":plate}), false).await["data"]
                    .clone();
            assert_eq!(saved["conditions"]["support_enabled"], enabled);
            assert_eq!(
                saved["conditions"]["support_interface_filament_id"],
                interface
            );
            assert_eq!(read(&base, &format!("/api/plates/{id}")).await, saved);
            assert_eq!(
                call(&client, "plate_get", json!({"id":id}), false).await["data"],
                saved
            );
        }
        client.cancel().await.unwrap();
    });
    assert!(rig.broker.prints().is_empty() && rig.ftp.uploads().is_empty());
}

#[test]
fn named_role_plate_conditions_round_trip_and_reject_unknown_assignments() {
    let mut rig = crate::common::Rig::new("mcp-roles");
    rig.launch();
    rig.seed();
    rig.files.lock().unwrap().insert(
        "role.3mf".into(),
        crate::common::fixture("material-roles.3mf"),
    );
    let base = rig.base.clone();
    let primary = rig.materials[0]["id"].clone();
    let secondary = rig.materials[1]["id"].clone();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let client = ().serve(StreamableHttpClientTransport::from_uri(format!("{base}/mcp"))).await.unwrap();
        let mut plate = call(&client,"plate_save",json!({"plate":{"name":"MCP roles","models":[{"name":"role.3mf","source":"role.3mf","quantity":2}],"conditions":{"filament_id":primary,"secondary_filament_id":secondary}}}),false).await["data"].clone();
        let id = plate["id"].as_str().unwrap().to_owned();
        for secondary in [Value::Null,primary,secondary] {
            let mut edit = crate::common::edit(&plate);
            edit["conditions"]["secondary_filament_id"] = secondary.clone();
            plate = call(&client,"plate_save",json!({"id":id,"plate":edit}),false).await["data"].clone();
            assert_eq!(plate["conditions"]["secondary_filament_id"],secondary);
            assert_eq!(plate["models"][0]["roles"],json!(["primary","secondary"]));
            assert_eq!(call(&client,"plate_get",json!({"id":id}),false).await["data"],plate);
            assert_eq!(read(&base,&format!("/api/plates/{id}")).await,plate);
        }
        let mut bad = crate::common::edit(&plate);
        bad["conditions"]["secondary_filament_id"] = json!("missing");
        call(&client,"plate_save",json!({"id":id,"plate":bad}),true).await;
        assert_eq!(read(&base,&format!("/api/plates/{id}")).await,plate);
        client.cancel().await.unwrap();
    });
    assert!(rig.broker.prints().is_empty() && rig.ftp.uploads().is_empty());
}

#[test]
fn mcp_save_and_retry_share_the_persistent_plate_result() {
    let mut rig = crate::common::Rig::new("mcp-plate-slice");
    rig.launch();
    rig.seed();
    rig.configure(None, None);
    let base = rig.base.clone();
    let plate_id = crate::common::id(&rig.plate).to_owned();
    let mut edited = crate::common::edit(&rig.plate);
    edited["conditions"]["sparse_infill_density"] = json!(25);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let client = ()
            .serve(StreamableHttpClientTransport::from_uri(format!(
                "{base}/mcp"
            )))
            .await
            .unwrap();
        let saved = call(
            &client,
            "plate_save",
            json!({"id":plate_id,"plate":edited}),
            false,
        )
        .await;
        assert_eq!(
            saved["data"]["conditions"]["sparse_infill_density"].as_f64(),
            Some(25.0)
        );
        call(&client, "plate_slice_retry", json!({"id":plate_id}), false).await;
        let result = tokio::time::timeout(std::time::Duration::from_secs(12), async {
            loop {
                let result = call(&client, "plate_slice_get", json!({"id":plate_id}), false).await
                    ["data"]["printers"][0]
                    .clone();
                if result["state"] == "ready" {
                    break result;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(result["seconds"], 1140);
        assert_eq!(result["printer_id"], "p1");
        assert_eq!(
            read(&base, &format!("/api/plates/{plate_id}/slice")).await["printers"][0],
            result
        );
        client.cancel().await.unwrap();
    });
    let calls = rig.traces().len();
    let job = rig.add(3);
    rig.ready(&job);
    assert_eq!(rig.traces().len(), calls);
    assert!(rig.broker.prints().is_empty() && rig.ftp.uploads().is_empty());
}

#[test]
fn printer_controls_and_live_status_share_the_rest_api() {
    let mut rig = crate::common::Rig::new("mcp-controls");
    rig.launch();
    rig.idle();
    let base = rig.base.clone();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let client = ()
            .serve(StreamableHttpClientTransport::from_uri(format!(
                "{base}/mcp"
            )))
            .await
            .unwrap();
        let reply = call(
            &client,
            "printer_control",
            json!({"printer_id":"p1","control":{"action":"light","on":false}}),
            false,
        )
        .await["data"]
            .clone();
        assert_eq!(reply["reply"], "success");
        call(
            &client,
            "printer_control",
            json!({"printer_id":"p1","control":{"action":"speed","level":7}}),
            true,
        )
        .await;
        call(
            &client,
            "printer_control",
            json!({"printer_id":"missing","control":{"action":"pause"}}),
            true,
        )
        .await;
        let printers = call(&client, "printers", json!({}), false).await["data"].clone();
        assert!(printers[0]["status"]["live"]["temperatures"].is_object());
        client.cancel().await.unwrap();
    });
    let controls: Vec<_> = rig
        .broker
        .records
        .lock()
        .unwrap()
        .controls
        .iter()
        .filter(|c| c.get("info").is_none())
        .cloned()
        .collect();
    assert_eq!(controls.len(), 1, "invalid controls are not sent");
    assert_eq!(controls[0]["system"]["command"], "ledctrl");
}

fn add_args(q: &Value, plate_id: &str, plate_version: i64) -> Value {
    json!({
        "printer_id": "p1",
        "epoch": q["epoch"],
        "generation": q["generation"],
        "request_id": q["request_id"],
        "plate_id": plate_id,
        "plate_version": plate_version,
    })
}

fn waiting_summary(q: &Value) -> Vec<Value> {
    q["waiting"]
        .as_array()
        .expect("waiting is a JSON array")
        .iter()
        .map(|job| {
            json!({
                "id": job["id"],
                "plate_id": job["plate_id"],
                "plate_version": job["plate_version"],
                "name": job["name"],
                "state": job["state"],
            })
        })
        .collect()
}

async fn assert_queue_add_rejected(
    client: &Client,
    base: &str,
    peer: &str,
    args: Value,
    expected_status: u64,
    before: &Value,
    context: &str,
) {
    let err = call(client, "queue_add", args, true).await;
    assert_eq!(
        err["status"], expected_status,
        "{context}: expected status {expected_status}, got {err}"
    );
    assert!(
        err["error"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "{context}: refusal must include a reason: {err}"
    );
    let after = read(base, "/api/queue?printer_id=p1").await;
    assert_eq!(
        waiting_summary(&after),
        waiting_summary(before),
        "{context}: rejected queue_add must not modify waiting jobs"
    );
    assert_eq!(
        after["generation"], before["generation"],
        "{context}: rejected queue_add must not advance queue generation"
    );
    assert_eq!(
        read(peer, "").await["count"],
        0,
        "{context}: rejected queue_add must not send print commands"
    );
}

async fn check_queue_add_guard_rejections(
    client: &Client,
    base: &str,
    peer: &str,
    before: &Value,
    valid_plate: &Value,
) {
    let valid_id = valid_plate["id"].as_str().expect("plate has string id");
    let valid_ver = valid_plate["version"]
        .as_i64()
        .expect("plate has integer version");
    let base_args = add_args(before, valid_id, valid_ver);

    let mut bad_printer = base_args.clone();
    bad_printer["printer_id"] = json!("not-a-printer");
    assert_queue_add_rejected(
        client,
        base,
        peer,
        bad_printer,
        404,
        before,
        "unknown printer",
    )
    .await;

    let mut bad_plate = base_args.clone();
    bad_plate["plate_id"] = json!("not-a-plate");
    assert_queue_add_rejected(client, base, peer, bad_plate, 404, before, "unknown plate").await;

    let mut extra = base_args.clone();
    extra["start"] = json!(true);
    let invalid = client
        .call_tool(
            CallToolRequestParams::new("queue_add")
                .with_arguments(extra.as_object().expect("args object").clone()),
        )
        .await;
    assert!(
        invalid.is_err() || invalid.expect("result").is_error == Some(true),
        "unknown field must be rejected"
    );

    let mut stale_ver = base_args.clone();
    stale_ver["plate_version"] = json!(valid_ver - 1);
    assert_queue_add_rejected(
        client,
        base,
        peer,
        stale_ver,
        409,
        before,
        "stale plate version",
    )
    .await;

    let mut stale_epoch = base_args.clone();
    stale_epoch["epoch"] = json!("old-epoch");
    assert_queue_add_rejected(client, base, peer, stale_epoch, 409, before, "stale epoch").await;

    let mut stale_gen = base_args.clone();
    stale_gen["generation"] = json!(before["generation"].as_i64().expect("gen") - 1);
    assert_queue_add_rejected(
        client,
        base,
        peer,
        stale_gen,
        409,
        before,
        "stale generation",
    )
    .await;

    let mut bad_req = base_args;
    bad_req["request_id"] = json!("not-a-uuid");
    assert_queue_add_rejected(
        client,
        base,
        peer,
        bad_req,
        400,
        before,
        "invalid request_id",
    )
    .await;
}

async fn save_cube_plate(client: &Client, name: &str, quantity: u64, filament_id: &Value) -> Value {
    call(
        client,
        "plate_save",
        json!({"plate":{
            "name": name,
            "models": [{"name":"parts/cube.stl","source":"parts/cube.stl","quantity":quantity}],
            "conditions": {"filament_id": filament_id},
        }}),
        false,
    )
    .await["data"]
        .clone()
}

async fn check_queue_add_material_rejections(
    client: &Client,
    base: &str,
    peer: &str,
    before: &Value,
) {
    let prod = call(
        client,
        "filament_product_save",
        json!({"data":{"name":"Unloaded PLA","vendor":"Bambu Lab","material":"PLA","bambu_filament_id":"GFA01"}}),
        false,
    )
    .await["data"]
        .clone();
    let color = call(
        client,
        "filament_color_save",
        json!({"product_id":prod["id"],"data":{"name":"Purple","color":"800080FF"}}),
        false,
    )
    .await["data"]
        .clone();
    let plate = save_cube_plate(client, "Unloaded plate", 2, &color["id"]).await;
    let args = add_args(
        before,
        plate["id"].as_str().expect("id"),
        plate["version"].as_i64().expect("version"),
    );
    assert_queue_add_rejected(
        client,
        base,
        peer,
        args.clone(),
        409,
        before,
        "missing machine material setting",
    )
    .await;

    call(
        client,
        "filament_setting_save",
        json!({"product_id":prod["id"],"data":{
            "machine_profile_key":"Bambu Lab P1S 0.4 nozzle",
            "base_profile_key":"Generic PLA High Speed @BBL X1C",
            "overrides_json":{"nozzle_temperature":215}
        }}),
        false,
    )
    .await;
    assert_eq!(
        call(
            client,
            "plate_admission",
            json!({"printer_id":"p1","plate_id":plate["id"]}),
            false,
        )
        .await["data"]["allowed"],
        false,
        "plate with unloaded material is not admitted"
    );
    assert_queue_add_rejected(client, base, peer, args, 409, before, "unloaded material").await;
}

async fn check_queue_add_fit_and_sync_rejections(
    client: &Client,
    base: &str,
    peer: &str,
    before: &Value,
    valid_plate: &Value,
    loaded_filament: &Value,
) {
    let unfit_plate = save_cube_plate(client, "Too many parts", 3, loaded_filament).await;
    let unfit_id = unfit_plate["id"].as_str().expect("unfit id");
    wait_value(
        base,
        &format!("/api/plates/{unfit_id}/slice"),
        "/printers/0/reason",
        json!("unfit"),
    )
    .await;
    assert_eq!(
        call(
            client,
            "plate_admission",
            json!({"printer_id":"p1","plate_id":unfit_id}),
            false,
        )
        .await["data"]["allowed"],
        false,
        "unfit plate is not admitted"
    );
    assert_queue_add_rejected(
        client,
        base,
        peer,
        add_args(
            before,
            unfit_id,
            unfit_plate["version"].as_i64().expect("unfit version"),
        ),
        409,
        before,
        "unfit plate",
    )
    .await;

    control(peer, json!({"disconnect": true})).await;
    wait_value(
        base,
        "/api/queue?printer_id=p1",
        "/printer/synchronized",
        json!(false),
    )
    .await;
    assert_queue_add_rejected(
        client,
        base,
        peer,
        add_args(
            before,
            valid_plate["id"].as_str().expect("plate id"),
            valid_plate["version"].as_i64().expect("plate version"),
        ),
        409,
        before,
        "unsynchronized printer",
    )
    .await;
    control(peer, json!({})).await;
    wait_value(
        base,
        "/api/queue?printer_id=p1",
        "/printer/synchronized",
        json!(true),
    )
    .await;
}

async fn check_queue_add_first_and_replay(
    client: &Client,
    base: &str,
    plate_a: &Value,
) -> (Value, String, Value) {
    let adm_a = call(
        client,
        "plate_admission",
        json!({"printer_id":"p1","plate_id":plate_a["id"]}),
        false,
    )
    .await["data"]
        .clone();
    assert_eq!(adm_a["allowed"], true, "plate A is admitted: {adm_a}");
    let q = call(client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
    let first_req = add_args(
        &q,
        plate_a["id"].as_str().expect("plate A id"),
        adm_a["plate_version"].as_i64().expect("plate A version"),
    );
    let (one, two) = tokio::join!(
        call(client, "queue_add", first_req.clone(), false),
        call(client, "queue_add", first_req.clone(), false)
    );
    let three = call(client, "queue_add", first_req.clone(), false).await;
    for res in [&one, &two, &three] {
        assert_eq!(
            res["data"]["waiting"]
                .as_array()
                .expect("waiting array")
                .len(),
            1,
            "replayed queue_add must not duplicate the job: {res}"
        );
        assert!(
            res["data"]["current"].is_null(),
            "queue_add must not start printing"
        );
    }
    let first_job_id = one["data"]["waiting"][0]["id"]
        .as_str()
        .expect("appended job has id")
        .to_owned();
    assert_eq!(
        two["data"]["waiting"][0]["id"], first_job_id,
        "concurrent replay returns same job"
    );
    assert_eq!(
        three["data"]["waiting"][0]["id"], first_job_id,
        "sequential replay returns same job"
    );
    let rest = read(base, "/api/queue?printer_id=p1").await;
    assert_eq!(
        rest["waiting"][0]["id"], first_job_id,
        "REST GET /api/queue reflects the added job"
    );
    assert_eq!(
        rest["waiting"][0]["plate_id"], plate_a["id"],
        "REST GET /api/queue has the added plate_id"
    );
    (first_req, first_job_id, rest)
}

async fn check_queue_add_second_and_conflicts(
    client: &Client,
    base: &str,
    peer: &str,
    first_req: Value,
    first_job_id: &str,
    rest_after_first: &Value,
    loaded_filament: &Value,
) {
    let mut plate_b = save_cube_plate(client, "Queue Add B", 2, loaded_filament).await;
    let mut reused_req = first_req;
    reused_req["plate_id"] = plate_b["id"].clone();
    assert_queue_add_rejected(
        client,
        base,
        peer,
        reused_req,
        409,
        rest_after_first,
        "reused request_id with different plate",
    )
    .await;

    let old_b_version = plate_b["version"].as_i64().expect("old version");
    let mut edit_b = crate::common::edit(&plate_b);
    edit_b["name"] = json!("Queue Add B v2");
    plate_b = call(
        client,
        "plate_save",
        json!({"id":plate_b["id"],"plate":edit_b}),
        false,
    )
    .await["data"]
        .clone();
    let q2 = call(client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
    assert_queue_add_rejected(
        client,
        base,
        peer,
        add_args(
            &q2,
            plate_b["id"].as_str().expect("plate B id"),
            old_b_version,
        ),
        409,
        rest_after_first,
        "stale plate_b version after edit",
    )
    .await;
    let adm_b = call(
        client,
        "plate_admission",
        json!({"printer_id":"p1","plate_id":plate_b["id"]}),
        false,
    )
    .await["data"]
        .clone();
    let added_b = call(
        client,
        "queue_add",
        add_args(
            &q2,
            plate_b["id"].as_str().expect("plate B id"),
            adm_b["plate_version"].as_i64().expect("plate B version"),
        ),
        false,
    )
    .await["data"]
        .clone();
    let rest_after_second = read(base, "/api/queue?printer_id=p1").await;
    assert_eq!(
        added_b["waiting"].as_array().expect("waiting").len(),
        2,
        "second queue_add appends to waiting tail"
    );
    assert_eq!(
        added_b["waiting"][0]["id"], first_job_id,
        "first job stays at head"
    );
    assert_eq!(
        added_b["waiting"][1]["plate_id"], plate_b["id"],
        "second job is at tail"
    );
    assert_eq!(
        waiting_summary(&rest_after_second),
        waiting_summary(&added_b),
        "REST GET /api/queue matches MCP queue_add result"
    );
    assert!(rest_after_second["current"].is_null(), "no job started");
    assert_eq!(read(peer, "").await["count"], 0, "no print command sent");
}

#[test]
fn queue_add_shares_rest_admission_guards_and_replay_detection() {
    let mut rig = crate::common::Rig::new("mcp-queue-add");
    rig.launch();
    rig.seed();
    let controller = rig.control();
    let peer = controller.base.clone();
    let base = rig.base.clone();
    let loaded_filament = rig.materials[0]["id"].clone();
    tokio::runtime::Runtime::new()
        .expect("tokio runtime starts")
        .block_on(async {
            let client = ()
                .serve(StreamableHttpClientTransport::from_uri(format!(
                    "{base}/mcp"
                )))
                .await
                .expect("MCP client connects");
            let tools = client.list_all_tools().await.expect("tools/list succeeds");
            assert!(
                tools.iter().any(|tool| tool.name == "queue_add"),
                "tools/list exposes queue_add"
            );

            let plate_a = save_cube_plate(&client, "Queue Add A", 2, &loaded_filament).await;
            let before = read(&base, "/api/queue?printer_id=p1").await;
            check_queue_add_guard_rejections(&client, &base, &peer, &before, &plate_a).await;
            check_queue_add_material_rejections(&client, &base, &peer, &before).await;
            check_queue_add_fit_and_sync_rejections(
                &client,
                &base,
                &peer,
                &before,
                &plate_a,
                &loaded_filament,
            )
            .await;
            let (first_req, first_job_id, rest_after_first) =
                check_queue_add_first_and_replay(&client, &base, &plate_a).await;
            check_queue_add_second_and_conflicts(
                &client,
                &base,
                &peer,
                first_req,
                &first_job_id,
                &rest_after_first,
                &loaded_filament,
            )
            .await;
            client.cancel().await.expect("MCP client shuts down");
        });
    assert!(
        rig.broker.prints().is_empty() && rig.ftp.uploads().is_empty(),
        "queue_add must never send print or upload commands"
    );
}

#[test]
fn queue_add_then_continue_starts_only_on_continue() {
    let mut rig = crate::common::Rig::new("mcp-queue-add-continue");
    rig.launch();
    rig.seed();
    let controller = rig.control();
    let peer = controller.base.clone();
    let base = rig.base.clone();
    let loaded_filament = rig.materials[0]["id"].clone();
    tokio::runtime::Runtime::new()
        .expect("tokio runtime starts")
        .block_on(async {
            let client = ()
                .serve(StreamableHttpClientTransport::from_uri(format!(
                    "{base}/mcp"
                )))
                .await
                .expect("MCP client connects");
            let plate = call(
                &client,
                "plate_save",
                json!({"plate":{
                    "name":"Add Then Print",
                    "models":[{"name":"parts/cube.stl","source":"parts/cube.stl","quantity":2}],
                    "conditions":{"filament_id":loaded_filament}
                }}),
                false,
            )
            .await["data"]
                .clone();
            let adm = call(
                &client,
                "plate_admission",
                json!({"printer_id":"p1","plate_id":plate["id"]}),
                false,
            )
            .await["data"]
                .clone();
            assert_eq!(adm["allowed"], true, "plate is admitted");
            let q =
                call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
            let queued = call(
                &client,
                "queue_add",
                add_args(
                    &q,
                    plate["id"].as_str().expect("plate id"),
                    adm["plate_version"].as_i64().expect("plate version"),
                ),
                false,
            )
            .await["data"]
                .clone();
            assert_eq!(
                queued["waiting"].as_array().expect("waiting").len(),
                1,
                "one waiting job"
            );
            assert_eq!(
                read(&peer, "").await["count"],
                0,
                "queue_add does not start printing"
            );

            let next_q =
                call(&client, "queue_get", json!({"printer_id":"p1"}), false).await["data"].clone();
            assert_eq!(next_q["allowed"]["next"], true, "queued job can be started");
            call(&client, "queue_continue", continuation(&next_q), false).await;
            wait_value(&peer, "", "/count", json!(1)).await;
            client.cancel().await.expect("MCP client shuts down");
        });
    assert_eq!(
        rig.broker.prints().len(),
        1,
        "print starts only after queue_continue"
    );
    assert_eq!(
        rig.ftp.uploads().len(),
        1,
        "upload happens only after queue_continue"
    );
}
