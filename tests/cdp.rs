use serde_json::json;
use std::path::Path;

#[path = "support/cdp.rs"]
mod cdp;

#[test]
fn chrome_args_include_required_headless_flags_and_exclude_single_process() {
    let args = cdp::chrome_args(Path::new("/tmp/test-profile"));

    for required in [
        "--remote-debugging-port=0",
        "--user-data-dir=/tmp/test-profile",
        "--window-size=1280,800",
        "--hide-scrollbars",
        "--no-first-run",
        "--no-default-browser-check",
        "--no-proxy-server",
        "--password-store=basic",
        "--use-mock-keychain",
        "--disable-gpu",
        "--disable-dev-shm-usage",
    ] {
        assert!(
            args.iter().any(|arg| arg == required),
            "missing required chrome flag {required}: {args:?}"
        );
    }
    assert!(
        !args.iter().any(|arg| arg.starts_with("--single-process")),
        "must not pass --single-process: {args:?}"
    );
}

#[test]
fn parse_ws_url_extracts_devtools_endpoint_from_stderr_log() {
    let log =
        "\nDevTools listening on ws://127.0.0.1:40359/devtools/browser/97ace592\n[WARNING] noise\n";
    assert_eq!(
        cdp::parse_ws_url(log).as_deref(),
        Some("ws://127.0.0.1:40359/devtools/browser/97ace592"),
        "should extract the DevTools WebSocket URL from stderr log"
    );
    assert_eq!(
        cdp::parse_ws_url("[WARNING] no endpoint yet\n"),
        None,
        "should return None until DevTools prints its listening URL"
    );
}

#[test]
fn normalize_cdp_url_handles_empty_valid_and_invalid_values() {
    assert_eq!(
        cdp::normalize_cdp_url(None),
        Ok(None),
        "unset CHROME_CDP_URL should launch a managed browser"
    );
    assert_eq!(
        cdp::normalize_cdp_url(Some("   ")),
        Ok(None),
        "blank CHROME_CDP_URL should launch a managed browser"
    );
    assert_eq!(
        cdp::normalize_cdp_url(Some(" ws://127.0.0.1:9222/devtools/browser/abc \n")),
        Ok(Some("ws://127.0.0.1:9222/devtools/browser/abc".to_owned())),
        "ws:// URL should be trimmed and accepted"
    );
    assert_eq!(
        cdp::normalize_cdp_url(Some("wss://example.test/devtools/browser/abc")),
        Ok(Some("wss://example.test/devtools/browser/abc".to_owned())),
        "wss:// URL should be accepted"
    );
    assert!(
        cdp::normalize_cdp_url(Some("http://127.0.0.1:9222")).is_err(),
        "non-WebSocket URL should be rejected"
    );
}

#[test]
fn truthy_follows_javascript_semantics() {
    for falsy in [json!(null), json!(false), json!(0), json!(0.0), json!("")] {
        assert!(!cdp::truthy(&falsy), "{falsy} should be falsy");
    }
    for truthy in [
        json!(true),
        json!(1),
        json!(-1),
        json!("ok"),
        json!([]),
        json!({}),
    ] {
        assert!(cdp::truthy(&truthy), "{truthy} should be truthy");
    }
}

#[test]
fn wrap_js_normalizes_args_and_guards_trailing_line_comments() {
    let no_args = cdp::wrap_js("return 1; // comment", &json!(null));
    assert!(
        no_args.contains("return 1; // comment\n}).apply(null, [])"),
        "null args should become [] and trailing comment must not swallow closing brace: {no_args}"
    );

    let single = cdp::wrap_js("return arguments[0];", &json!("card"));
    assert!(
        single.ends_with(".apply(null, [\"card\"])"),
        "scalar arg should be wrapped in a 1-element array: {single}"
    );

    let many = cdp::wrap_js("return arguments.length;", &json!([1, "two"]));
    assert!(
        many.ends_with(".apply(null, [1,\"two\"])"),
        "array args should be forwarded as-is: {many}"
    );
}

#[test]
fn key_code_maps_supported_navigation_keys() {
    for (key, expected) in [
        ("Tab", 9),
        ("Enter", 13),
        ("Escape", 27),
        (" ", 32),
        ("ArrowRight", 39),
        ("ArrowDown", 40),
    ] {
        assert_eq!(
            cdp::key_code(key),
            Some(expected),
            "{key} key code should be {expected}"
        );
    }
    assert_eq!(
        cdp::key_code("UnknownKey"),
        None,
        "unknown key should return None"
    );
}

#[test]
fn mouse_event_spec_maps_supported_pointer_actions() {
    assert_eq!(
        cdp::mouse_event_spec("pressed"),
        Some(("mousePressed", "left", 1, 1)),
        "pressed should hold left button with clickCount 1"
    );
    assert_eq!(
        cdp::mouse_event_spec("moved"),
        Some(("mouseMoved", "left", 0, 1)),
        "moved should keep left button held while dragging"
    );
    assert_eq!(
        cdp::mouse_event_spec("hovered"),
        Some(("mouseMoved", "none", 0, 0)),
        "hovered should move with no button pressed"
    );
    assert_eq!(
        cdp::mouse_event_spec("released"),
        Some(("mouseReleased", "left", 1, 0)),
        "released should release left button with clickCount 1"
    );
    assert_eq!(
        cdp::mouse_event_spec("unknown"),
        None,
        "unknown mouse kind should return None"
    );
}

#[test]
fn touch_points_clears_points_on_touch_end() {
    assert_eq!(
        cdp::touch_points("touchStart", 12.0, 34.0),
        json!([{"x": 12.0, "y": 34.0}]),
        "touchStart should carry the touch coordinate"
    );
    assert_eq!(
        cdp::touch_points("touchMove", 15.5, 40.0),
        json!([{"x": 15.5, "y": 40.0}]),
        "touchMove should carry the touch coordinate"
    );
    assert_eq!(
        cdp::touch_points("touchEnd", 15.5, 40.0),
        json!([]),
        "touchEnd should send an empty touchPoints list"
    );
}
