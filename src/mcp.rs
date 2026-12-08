//! MCP tools call the existing in-process API, including its validation and locks.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request},
};
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig},
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

type ApiResult = Result<Value, Value>;
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Search {
    #[serde(default)]
    q: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Id {
    id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Save<T> {
    /// Omit for creation; use an ID returned by a read for replacement.
    id: Option<String>,
    data: T,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProductEntry<T> {
    product_id: String,
    /// Omit for creation; use a color/setting ID for replacement.
    id: Option<String>,
    data: T,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlateSave {
    /// Omit for creation. An update requires plate.version from `plate_get`.
    id: Option<String>,
    /// Full replacement, including every model and all desired conditions.
    plate: crate::plates::Edit,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Machine {
    machine: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaterialProfiles {
    product_id: String,
    machine: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Printer {
    printer_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueueAdd {
    printer_id: String,
    epoch: String,
    generation: i64,
    request_id: String,
    plate_id: String,
    /// Current `plate_version` from `plate_admission` or `plate_get`.
    plate_version: i64,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Continue {
    printer_id: String,
    epoch: String,
    generation: i64,
    request_id: String,
    /// `queue_get` waiting[0].id, or null when the queue has no waiting jobs.
    #[schemars(required)]
    #[serde(deserialize_with = "nullable_id")]
    next_job: Option<String>,
    /// `queue_get` current.id after removal, or null for the first print.
    #[schemars(required)]
    #[serde(deserialize_with = "nullable_id")]
    removed_job: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Retry {
    printer_id: String,
    epoch: String,
    generation: i64,
    request_id: String,
    /// `queue_get` current.id. Retry this exact `needs_attention` job from the beginning.
    expected_job: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Assign {
    printer_id: String,
    slot_id: String,
    revision: i64,
    /// Color ID, or null to clear the mapping.
    #[schemars(required)]
    #[serde(deserialize_with = "nullable_id")]
    filament_id: Option<String>,
}
fn nullable_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(d)
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Resolve {
    printer_id: String,
    filament_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Prioritize {
    printer_id: String,
    priority: crate::ams::Priority,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrinterControl {
    printer_id: String,
    control: crate::bambu::Control,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Admission {
    printer_id: String,
    plate_id: String,
}

#[derive(Clone)]
struct Tools {
    api: Router,
    tool_router: ToolRouter<Self>,
}
fn failure(status: u16, message: &str) -> Value {
    json!({"status":status,"error":message})
}
fn answer(result: ApiResult) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(json!({"data":value})),
        Err(error) => CallToolResult::structured_error(error),
    }
}
fn plate_answer(result: ApiResult) -> CallToolResult {
    match result {
        Ok(plate) => CallToolResult::structured(
            json!({"ui_path":format!("/plates/{}",plate["id"].as_str().expect("plate ID")),"data":plate}),
        ),
        Err(error) => CallToolResult::structured_error(error),
    }
}
impl Tools {
    async fn api(
        &self,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> ApiResult {
        // Only fixed routes reach this function. Encode each argument as a single segment.
        if path
            .iter()
            .any(|part| part.is_empty() || matches!(*part, "." | ".."))
        {
            return Err(failure(400, "Invalid ID"));
        }
        let mut url = reqwest::Url::parse("http://in-process/").expect("fixed URL");
        url.path_segments_mut()
            .expect("HTTP URL")
            .clear()
            .extend(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().copied());
        }
        let uri = url
            .as_str()
            .strip_prefix("http://in-process")
            .expect("fixed API origin");
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
            .expect("encoded API request");
        let response = self
            .api
            .clone()
            .oneshot(request)
            .await
            .expect("infallible router");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .map_err(|_| {
                failure(
                    500,
                    "API response could not be read; inspect saved state before retrying",
                )
            })?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| json!({"error":String::from_utf8_lossy(&bytes)}))
        };
        if status.is_success() {
            Ok(value)
        } else {
            Err(failure(
                status.as_u16(),
                value["error"].as_str().unwrap_or("API request failed"),
            ))
        }
    }
    async fn machine_options(&self, machine: Option<&str>) -> ApiResult {
        let printers = self
            .api(Method::GET, &["api", "printers"], &[], None)
            .await?;
        let machines: std::collections::BTreeSet<_> = printers
            .as_array()
            .expect("printer list")
            .iter()
            .filter_map(|p| p["machine_profile_key"].as_str())
            .collect();
        let profiles = if let Some(machine) = machine {
            if !machines.contains(machine) {
                return Err(failure(409, "Register a matching machine and nozzle first"));
            }
            self.api(
                Method::GET,
                &["api", "slicer", "profiles"],
                &[("machine", machine)],
                None,
            )
            .await?
        } else {
            Value::Null
        };
        Ok(json!({"machines":machines,"profiles":profiles}))
    }
}
#[tool_router]
impl Tools {
    #[tool(
        description = "List/search published SCAD 3MF or legacy STL references. q is optional fuzzy search. Save a returned path; model roles are resolved when the plate is saved. This does not publish SCAD.",
        annotations(read_only_hint = true)
    )]
    async fn scad_models(&self, Parameters(a): Parameters<Search>) -> CallToolResult {
        answer(
            self.api(
                Method::GET,
                &["api", "scad", "models"],
                &[("q", &a.q)],
                None,
            )
            .await,
        )
    }
    #[tool(
        description = "List/search saved plates and their current composition, version and nullable conditions. Archived plates are excluded; plate_get still reads them. Reconcile an uncertain create here before retrying.",
        annotations(read_only_hint = true)
    )]
    async fn plate_list(&self, Parameters(a): Parameters<Search>) -> CallToolResult {
        answer(
            self.api(Method::GET, &["api", "plates"], &[("q", &a.q)], None)
                .await,
        )
    }
    #[tool(
        description = "Read a saved plate, version, composition and management UI path relative to this server. Saving is separate from queue admission.",
        annotations(read_only_hint = true)
    )]
    async fn plate_get(&self, Parameters(a): Parameters<Id>) -> CallToolResult {
        plate_answer(
            self.api(Method::GET, &["api", "plates", &a.id], &[], None)
                .await,
        )
    }
    #[tool(
        description = "Read the saved plate's calculation on every registered printer: printers[] with printer_id, printer_name, machine_profile_key, state, seconds, error and reason (unfit: the models do not fit that printer's bed; material_setting: the material has no setting for that machine). Saving starts calculation in the background; a ready result does not start printing.",
        annotations(read_only_hint = true)
    )]
    async fn plate_slice_get(&self, Parameters(a): Parameters<Id>) -> CallToolResult {
        answer(
            self.api(Method::GET, &["api", "plates", &a.id, "slice"], &[], None)
                .await,
        )
    }
    #[tool(
        description = "Recheck and retry a saved plate's calculation on every printer after correcting its model or material conditions. Valid G-code per plate and printer is shared across queue entries and survives queue deletion and restart. Does not enqueue or start printing."
    )]
    async fn plate_slice_retry(&self, Parameters(a): Parameters<Id>) -> CallToolResult {
        answer(
            self.api(Method::POST, &["api", "plates", &a.id, "slice"], &[], None)
                .await,
        )
    }
    #[tool(
        description = "Create or replace a saved plate: what to make (models and quantities, materials, infill, walls, brim, support, start options). The printer owns the machine/nozzle, process and build plate; sending required_machine_profile_key, process_profile_key or bed_type is an input error. Omit id for create; for update read first and supply current plate.version and ALL models. Preserve uploaded model IDs. SCAD source must exist. On create, omitted/null material and infill/wall conditions use the saved defaults and first usable material in the default printer's synchronized AMS; explicit values win. On update, omitted/null fields clear conditions; send values to preserve them. Never invent conditions. Saving starts background slicing; G-code is stored in SQLite and reused across queues. Check plate_slice_get for calculation results; saving success does not mean slicing success. Does not enqueue or start printing. On an uncertain response, use plate_list/get before any new create."
    )]
    async fn plate_save(&self, Parameters(a): Parameters<PlateSave>) -> CallToolResult {
        let result = if let Some(id) = a.id {
            self.api(
                Method::PUT,
                &["api", "plates", &id],
                &[],
                Some(json!(a.plate)),
            )
            .await
        } else {
            self.api(
                Method::POST,
                &["api", "plates", "import"],
                &[],
                Some(json!(a.plate)),
            )
            .await
        };
        plate_answer(result)
    }
    #[tool(
        description = "List filament products with all colors and shared machine settings. Color IDs are the filament_id used by plates and AMS. Reconcile uncertain creates using this list.",
        annotations(read_only_hint = true)
    )]
    async fn filament_products(&self) -> CallToolResult {
        answer(
            self.api(Method::GET, &["api", "filament-products"], &[], None)
                .await,
        )
    }
    #[tool(
        description = "Read one product, colors, common settings and resolved temperatures. Never copy a setting per color.",
        annotations(read_only_hint = true)
    )]
    async fn filament_product(&self, Parameters(a): Parameters<Id>) -> CallToolResult {
        answer(
            self.api(Method::GET, &["api", "filament-products", &a.id], &[], None)
                .await,
        )
    }
    #[tool(
        description = "Create a product (omit id) or replace its common name/vendor/material/Bambu ID (supply id). Read existing products first; after an uncertain write, read before retrying."
    )]
    async fn filament_product_save(
        &self,
        Parameters(a): Parameters<Save<crate::products::ProductData>>,
    ) -> CallToolResult {
        answer(if let Some(id) = a.id {
            self.api(
                Method::PUT,
                &["api", "filament-products", &id],
                &[],
                Some(json!(a.data)),
            )
            .await
        } else {
            self.api(
                Method::POST,
                &["api", "filament-products"],
                &[],
                Some(json!(a.data)),
            )
            .await
        })
    }
    #[tool(
        description = "Add a color to an existing product (omit id), or replace its color name/exact eight-digit RGBA (supply color id). Common temperature settings are automatically shared. Read the product after an uncertain result before retrying."
    )]
    async fn filament_color_save(
        &self,
        Parameters(a): Parameters<ProductEntry<crate::products::ColorData>>,
    ) -> CallToolResult {
        answer(if let Some(id) = a.id {
            self.api(
                Method::PUT,
                &["api", "filament-products", &a.product_id, "colors", &id],
                &[],
                Some(json!(a.data)),
            )
            .await
        } else {
            self.api(
                Method::POST,
                &["api", "filament-products", &a.product_id, "colors"],
                &[],
                Some(json!(a.data)),
            )
            .await
        })
    }
    #[tool(
        description = "Create (omit id) or replace (supply setting id) one product's shared machine/nozzle setting and explicit temperature overrides. All colors share it. Read available profiles first. No arbitrary G-code keys. Read back after an uncertain write."
    )]
    async fn filament_setting_save(
        &self,
        Parameters(a): Parameters<ProductEntry<crate::filament::SettingData>>,
    ) -> CallToolResult {
        answer(if let Some(id) = a.id {
            self.api(
                Method::PUT,
                &["api", "filament-products", &a.product_id, "settings", &id],
                &[],
                Some(json!(a.data)),
            )
            .await
        } else {
            self.api(
                Method::POST,
                &["api", "filament-products", &a.product_id, "settings"],
                &[],
                Some(json!(a.data)),
            )
            .await
        })
    }
    #[tool(
        description = "Read compatible material base profiles/temperatures for a product and explicit machine/nozzle key.",
        annotations(read_only_hint = true)
    )]
    async fn filament_profiles(
        &self,
        Parameters(a): Parameters<MaterialProfiles>,
    ) -> CallToolResult {
        answer(
            self.api(
                Method::GET,
                &["api", "filament-products", &a.product_id, "profiles"],
                &[("machine", &a.machine)],
                None,
            )
            .await,
        )
    }
    #[tool(
        description = "Search color materials by product/vendor/material/color. Returned IDs are suitable for plate conditions and AMS mapping.",
        annotations(read_only_hint = true)
    )]
    async fn filaments_search(&self, Parameters(a): Parameters<Search>) -> CallToolResult {
        answer(
            self.api(Method::GET, &["api", "filaments"], &[("q", &a.q)], None)
                .await,
        )
    }
    #[tool(
        description = "Read registered physical printers and reported status. A required machine/nozzle profile is not a physical printer ID.",
        annotations(read_only_hint = true)
    )]
    async fn printers(&self) -> CallToolResult {
        answer(self.api(Method::GET, &["api", "printers"], &[], None).await)
    }
    #[tool(
        description = "Send one operator control to an explicit physical printer: pause, resume, stop the current print; print speed 1-4; chamber light; nozzle/bed temperature; part/aux/chamber fan percent; load an AMS tray (0-15) or the external spool (254) at a nozzle temperature, unload; AMS resume/reset/done after a filament error; auto recovery, sound, AMS reading options; camera recording/timelapse; calibration; skip objects; clear an error; firmware version. Only on the user's explicit instruction for that printer: these act on the physical machine. Returns reply success/rejected/none; none means sent without an answer, so read printers for the reported state before acting again. Never use it to start a print; use the queue."
    )]
    async fn printer_control(&self, Parameters(a): Parameters<PrinterControl>) -> CallToolResult {
        answer(
            self.api(
                Method::POST,
                &["api", "printers", &a.printer_id, "control"],
                &[],
                Some(json!(a.control)),
            )
            .await,
        )
    }
    #[tool(
        description = "Read one printer's AMS observations, mapping IDs/revisions, current flag and priority groups. Unconfirmed observations are not current inventory.",
        annotations(read_only_hint = true)
    )]
    async fn ams_get(&self, Parameters(a): Parameters<Printer>) -> CallToolResult {
        answer(
            self.api(
                Method::GET,
                &["api", "printers", &a.printer_id, "ams"],
                &[],
                None,
            )
            .await,
        )
    }
    #[tool(
        description = "Assign an existing color ID to an AMS slot, or explicitly pass filament_id:null to clear it. Requires the current observed revision; conflicts require rereading ams_get. Does not move filament or start printing."
    )]
    async fn ams_assign(&self, Parameters(a): Parameters<Assign>) -> CallToolResult {
        answer(
            self.api(
                Method::PUT,
                &["api", "printers", &a.printer_id, "ams", &a.slot_id],
                &[],
                Some(json!({"revision":a.revision,"filament_id":a.filament_id})),
            )
            .await,
        )
    }
    #[tool(
        description = "Read the usable slots and preferred initial slot for one material on one printer, using the same resolver as queue admission.",
        annotations(read_only_hint = true)
    )]
    async fn ams_resolve(&self, Parameters(a): Parameters<Resolve>) -> CallToolResult {
        answer(
            self.api(
                Method::GET,
                &["api", "printers", &a.printer_id, "ams", "resolve"],
                &[("filament_id", &a.filament_id)],
                None,
            )
            .await,
        )
    }
    #[tool(
        description = "Replace the complete priority group for an exact product/color on one printer. Supply every current slot ID and revision in the desired order. Stale/missing/duplicate members fail atomically. Does not change native refill or start printing."
    )]
    async fn ams_prioritize(&self, Parameters(a): Parameters<Prioritize>) -> CallToolResult {
        answer(
            self.api(
                Method::PUT,
                &["api", "printers", &a.printer_id, "ams", "priority"],
                &[],
                Some(json!(a.priority)),
            )
            .await,
        )
    }
    #[tool(
        description = "Read deduplicated owned machine/nozzle keys. Pass one explicit returned machine to read compatible process/material/bed choices for printer settings and per-machine material settings. Plates do not take a machine, process or bed.",
        annotations(read_only_hint = true)
    )]
    async fn plate_options(&self, Parameters(a): Parameters<Machine>) -> CallToolResult {
        answer(self.machine_options(a.machine.as_deref()).await)
    }
    #[tool(
        description = "Read queue admission for a saved plate on an explicit physical printer, including its current version, the feed the printer uses now (the AMS while one is attached, else the external spool), allowed flag and reason. Saving a plate does not imply it can be queued. This never enqueues or starts printing.",
        annotations(read_only_hint = true)
    )]
    async fn plate_admission(&self, Parameters(a): Parameters<Admission>) -> CallToolResult {
        answer(
            self.api(
                Method::GET,
                &["api", "queue"],
                &[("printer_id", &a.printer_id), ("plate_id", &a.plate_id)],
                None,
            )
            .await
            .map(|value| value["admission"].clone()),
        )
    }
    #[tool(
        description = "Read one explicit printer's queue, current job, waiting head, hold reasons, allowed actions, recovery.next_reason/retry_reason/discard_reason and epoch/generation/request_id. Does not start printing. Use printers to resolve the physical printer; never infer it from a machine model alone.",
        annotations(read_only_hint = true)
    )]
    async fn queue_get(&self, Parameters(a): Parameters<Printer>) -> CallToolResult {
        answer(
            self.api(
                Method::GET,
                &["api", "queue"],
                &[("printer_id", &a.printer_id)],
                None,
            )
            .await,
        )
    }
    #[tool(
        description = "Append a saved plate to an explicit physical printer's waiting queue without starting printing. First check plate_admission (allowed and plate_version) and read queue_get for epoch, generation and request_id; use printers to resolve the physical printer rather than inferring from a machine model alone. Shares the REST queue add admission and concurrency guards (missing or unloaded material, missing machine material setting, models that do not fit the bed, unsynchronized printer, stale plate_version, stale epoch/generation and request_id replay). Returns the updated queue including the appended waiting job ID, or an error reason without modifying the queue. Never starts or transfers a print; use queue_continue after confirming the build plate is empty to start printing. On a lost response, resend the exact same arguments so request_id prevents duplicate addition. On 409, reread plate_admission and queue_get and report the changed state or refusal reason."
    )]
    async fn queue_add(&self, Parameters(a): Parameters<QueueAdd>) -> CallToolResult {
        answer(
            self.api(
                Method::POST,
                &["api", "queue"],
                &[("printer_id", &a.printer_id)],
                Some(json!({
                    "epoch": a.epoch,
                    "generation": a.generation,
                    "request_id": a.request_id,
                    "action": {
                        "type": "add",
                        "plate_id": a.plate_id,
                        "plate_version": a.plate_version
                    }
                })),
            )
            .await,
        )
    }
    #[tool(
        description = "Start/continue the waiting head after the user has made the build plate empty and ready. One clear instruction such as 'removed it, continue' with an established printer/continuation context is sufficient; do not ask for the same confirmation again. Read queue_get and pass its epoch/generation/request_id, waiting[0].id as next_job, and current.id as removed_job (null for first print). To discard a removable current job without starting anything, pass next_job:null with removed_job. Its confirmed stopped target survives cleanup and restart, so a later explicit continuation can start the waiting head. With no current or waiting job, do not call. Respect allowed.next/discard and hold reasons; never skip the head. To restart a needs_attention job from the beginning, use queue_retry. Never call merely because FINISH arrived, a page opened or the server restarted. On a lost response, resend exactly the same arguments. On 409, read and report the changed target; never silently substitute another job. Uses the same guarded queue API as the UI."
    )]
    async fn queue_continue(&self, Parameters(a): Parameters<Continue>) -> CallToolResult {
        let action = match (a.next_job, a.removed_job) {
            (Some(next), removed) => {
                json!({"type":"next","expected_job":next,"removed_job":removed,"cleared":true})
            }
            (None, Some(removed)) => {
                json!({"type":"discard","expected_job":removed,"cleared":true})
            }
            (None, None) => {
                return answer(Err(failure(
                    400,
                    "Specify a waiting head or a completed removal target",
                )));
            }
        };
        answer(self.api(Method::POST, &["api", "queue"], &[("printer_id", &a.printer_id)],
            Some(json!({"epoch":a.epoch,"generation":a.generation,"request_id":a.request_id,"action":action}))).await)
    }
    #[tool(
        description = "Restart the exact needs_attention job from the beginning as a new attempt, using the latest saved plate, model sources, material settings and matching cached G-code (waits for calculation when needed). First read queue_get and use its current.id as expected_job with the returned epoch/generation/request_id; respect allowed.retry and recovery.retry_reason. Requires the user's explicit instruction to reprint this job and confirmation that the build plate is empty and returned. Once these are established in the conversation, do not ask the same confirmation again. A stopped/FAILED report or opening the page alone is not authorization. Uses the same guarded Retry API as the Web UI, never direct SQL or a separate printer start path. On a lost response, resend exactly the same arguments. On 409, reread and report the changed target/reason; never silently substitute another job. Use queue_continue only for ordinary waiting-head continuation."
    )]
    async fn queue_retry(&self, Parameters(a): Parameters<Retry>) -> CallToolResult {
        answer(
            self.api(
                Method::POST,
                &["api", "queue"],
                &[("printer_id", &a.printer_id)],
                Some(
                    json!({"epoch":a.epoch,"generation":a.generation,"request_id":a.request_id,
                "action":{"type":"retry","expected_job":a.expected_job,"cleared":true}}),
                ),
            )
            .await,
        )
    }
}
#[allow(unknown_lints, clippy::unused_async_trait_impl)] // rmcp generates async trait methods.
#[tool_handler(router=self.tool_router)]
impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        )
    }
}
pub(crate) fn mount(api: Router) -> Router {
    let handler = Tools {
        api: api.clone(),
        tool_router: Tools::tool_router(),
    };
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        // The service already uses a trusted LAN/Tailscale boundary and same-origin writes.
        StreamableHttpServerConfig::default()
            .disable_allowed_hosts()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_max_request_body_bytes(256 * 1024),
    );
    api.nest_service("/mcp", service)
        .layer(axum::middleware::from_fn(crate::plate_api::same_origin))
}
