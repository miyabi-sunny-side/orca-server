use crate::common::peers::{Action, Peer, SECRET, certificate};
use crate::common::*;
use serde_json::json;
use std::{sync::atomic::Ordering, thread, time::Duration};

#[test]
fn isolated_queue_uploads_exact_artifact() {
    let mut rig = Rig::new("fixture-smoke");
    rig.launch();
    rig.seed();
    let job = rig.add(3);
    rig.next(&job, 200);
    until(|| rig.broker.prints().len() == 1, 12);
    let command = &rig.broker.prints()[0];
    assert_eq!(command["url"], format!("ftp:///{}", rig.ftp.uploads()[0]));
    assert_eq!(command["ams_mapping"], json!([3]));
    assert_eq!(command["param"], "Metadata/plate_1.gcode");
    assert_eq!(command["use_ams"], true);
    assert_eq!(
        rig.ftp.contents()[0],
        std::fs::read(rig.artifact("print.gcode.3mf")).unwrap()
    );
    rig.check();
}

#[allow(clippy::too_many_lines)] // Follow synchronization, reconnect and certificate rejection together.
fn mqtt(version: &str) {
    let mut rig = Rig::with_options("mqtt", version, None);
    rig.env.insert("LOG_LEVEL".into(), "trace".into());
    rig.full["print"]["access_code"] = json!(SECRET);
    rig.launch();
    let status = || rig.get("/api/printer/status");
    assert_eq!(
        status()["connection"],
        "synchronizing",
        "connection is synchronizing before the first full report"
    );
    assert_eq!(
        status()["ready_to_print"],
        false,
        "printer is not ready before synchronizing"
    );
    rig.broker.report(
        serde_json::to_vec(&rig.full).expect("full report serializes to JSON"),
        true,
        None,
    );
    rig.broker.send(
        &json!({"print":{"command":"push_status","msg":1,"gcode_state":"IDLE","print_error":0}}),
    );
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        status()["synchronized"],
        false,
        "an incremental report must not synchronize"
    );
    rig.broker.send(&rig.full);
    until(|| status()["ready_to_print"] == true, 12);
    rig.broker.send(&json!({"print":{"command":"push_status","msg":1,"gcode_state":"RUNNING","mc_percent":25,"ams":{"ams":[{"id":"0","tray":[{"id":"0","remain":60}]}]}}}));
    until(|| status()["print"]["percent"] == 25, 12);
    let observed = status();
    assert_eq!(
        observed["ready_to_print"], false,
        "a RUNNING printer is not ready to print"
    );
    assert_eq!(
        observed["ams"]["units"][0]["trays"][0]["material"], "PLA",
        "AMS tray material comes from the full report"
    );
    assert_eq!(
        observed["ams"]["units"][0]["trays"][0]["remaining_percent"], 60,
        "incremental report updates the AMS tray remain"
    );
    rig.broker.report(
        serde_json::to_vec(&rig.full).expect("full report serializes to JSON"),
        false,
        Some("device/OTHER/report"),
    );
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        status()["print"]["state"],
        "RUNNING",
        "reports for another device are ignored"
    );
    rig.broker.action(Action::Disconnect);
    until(|| status()["connection"] == "disconnected", 12);
    until(|| rig.broker.requests().len() == 2, 12);
    assert_eq!(
        status()["synchronized"],
        false,
        "disconnect clears synchronization"
    );
    assert!(
        status()["print"]["state"].is_null(),
        "disconnect clears the print state"
    );
    rig.broker
        .send(&json!({"print":{"command":"push_status","msg":1,"mc_percent":50}}));
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        status()["ready_to_print"],
        false,
        "an incremental report after reconnect does not make the printer ready"
    );
    let mut resumed = rig.full.clone();
    resumed["print"]["gcode_state"] = json!("RUNNING");
    resumed["print"]["mc_percent"] = json!(50);
    rig.broker.send(&resumed);
    until(|| status()["synchronized"] == true, 12);
    assert_eq!(
        status()["print"]["state"],
        "RUNNING",
        "the resumed full report restores the print state"
    );
    assert_eq!(
        status()["ready_to_print"],
        false,
        "a RUNNING printer is not ready to print"
    );
    rig.broker.report(b"broken".to_vec(), false, None);
    until(|| status()["synchronized"] == false, 12);
    rig.broker.send(&rig.full);
    until(|| status()["ready_to_print"] == true, 12);
    rig.broker.action(Action::InvalidLogin);
    until(|| status()["connection"] == "disconnected", 12);
    rig.stop(false);
    certificate(rig.root.path(), "other", version);
    let wrong = Peer::broker(rig.root.path(), "other", crate::common::peers::SERIAL);
    rig.env.insert(
        "PLATES_DIR".into(),
        rig.root.path().join("wrong-store").display().to_string(),
    );
    rig.env
        .insert("P1_MQTT_PORT".into(), wrong.port.to_string());
    rig.launch();
    until(|| wrong.tls_failures.load(Ordering::SeqCst) > 0, 12);
    until(
        || rig.get("/api/printer/status")["connection"] == "disconnected",
        12,
    );
    assert_eq!(
        rig.get("/api/printer/status")["ready_to_print"],
        false,
        "a printer behind a rejected certificate is not ready"
    );
    assert!(
        wrong.requests().is_empty(),
        "no MQTT request reaches a broker with the wrong certificate"
    );
    rig.stop(false);
    rig.env.retain(|k, _| !k.starts_with("P1_"));
    rig.env.insert(
        "PLATES_DIR".into(),
        rig.root
            .path()
            .join("unconfigured-store")
            .display()
            .to_string(),
    );
    rig.launch();
    let status = rig.get("/api/printer/status");
    assert_eq!(
        status["connection"], "unconfigured",
        "a printer without P1_ settings is unconfigured"
    );
    assert_eq!(
        status["ready_to_print"], false,
        "an unconfigured printer is not ready"
    );
    rig.stop(false);
    rig.check();
    for path in [
        &rig.store,
        &rig.root.path().join("wrong-store"),
        &rig.root.path().join("unconfigured-store"),
    ] {
        no_secret_files(path);
    }
}
#[test]
fn mqtt_v1() {
    mqtt("v1");
}
#[test]
fn mqtt_v3() {
    mqtt("v3");
}

#[allow(clippy::too_many_lines)] // One start lifecycle checks protocol failures without changing its fixture.
fn printer_start(version: &str) {
    let mut rig = Rig::with_options("printer-start", version, None);
    rig.env.insert("P1_START_TIMEOUT_SECS".into(), "3".into());
    certificate(rig.root.path(), "other", version);
    let wrong = Peer::ftps(rig.root.path(), "other");
    rig.launch();
    rig.seed();
    let mut job = rig.add(3);
    rig.next(&job, 200);
    until(|| rig.broker.prints().len() == 1, 12);
    let command = rig.broker.prints()[0].clone();
    assert_eq!(
        command["url"],
        format!("ftp:///{}", rig.ftp.uploads()[0]),
        "print command points to the uploaded file"
    );
    assert_eq!(
        command["param"], "Metadata/plate_1.gcode",
        "print command selects plate 1 gcode"
    );
    assert_eq!(
        command["ams_mapping"],
        json!([3]),
        "print command maps the job to AMS slot 3"
    );
    assert_eq!(command["use_ams"], true, "print command uses the AMS");
    assert_eq!(
        rig.ftp.contents().last().expect("a file was uploaded"),
        &std::fs::read(rig.artifact("print.gcode.3mf")).expect("print artifact is readable"),
        "uploaded file matches the built artifact"
    );
    rig.start_phase("awaiting_confirmation");
    rig.broker.send(
        &json!({"print":{"command":"project_file","sequence_id":"wrong","result":"success"}}),
    );
    thread::sleep(Duration::from_millis(100));
    rig.start_phase("awaiting_confirmation");
    rig.broker.send(&json!({"print":{"command":"project_file","sequence_id":command["sequence_id"],"result":"success"}}));
    rig.start_phase("accepted");
    assert_eq!(
        rig.queue()["current"]["state"],
        "preparing",
        "an accepted start shows the job as preparing"
    );
    let mut unrelated = rig.full.clone();
    unrelated["print"] = merge(
        &unrelated["print"],
        &json!({"gcode_state":"RUNNING","subtask_name":"not-our-job","gcode_file":"other.gcode.3mf"}),
    );
    rig.broker.send(&unrelated);
    thread::sleep(Duration::from_millis(100));
    rig.start_phase("accepted");
    rig.report("RUNNING");
    rig.start_phase("printing");
    rig.broker.action(Action::Disconnect);
    rig.start_phase("unknown");
    until(|| rig.broker.requests().len() == 2, 12);
    assert_eq!(
        rig.broker.prints().len(),
        1,
        "reconnect does not resend the print command"
    );
    rig.report("RUNNING");
    rig.start_phase("printing");
    rig.report("FINISH");
    rig.start_phase("finished");
    rig.discard();
    rig.idle();
    job = rig.add(3);
    rig.ftp.action(Action::Fail);
    rig.next(&job, 200);
    rig.start_phase("upload_failed");
    assert_eq!(
        rig.broker.prints().len(),
        1,
        "a failed upload does not send a print command"
    );
    let retry = |rig: &Rig, job: &serde_json::Value| {
        rig.send(
            json!({"type":"retry","expected_job":job["id"],"cleared":true}),
            200,
        )
    };
    rig.ftp.action(Action::Wait);
    retry(&rig, &job);
    until(|| rig.ftp.received.load(Ordering::SeqCst), 10);
    let mut busy = rig.full.clone();
    busy["print"]["gcode_state"] = json!("RUNNING");
    rig.broker.send(&busy);
    until(|| rig.queue()["printer"]["ready_to_print"] == false, 12);
    rig.ftp.release();
    rig.start_phase("not_sent");
    assert_eq!(
        rig.broker.prints().len(),
        1,
        "an upload to a busy printer does not send a print command"
    );
    rig.idle();
    retry(&rig, &job);
    until(|| rig.broker.prints().len() == 2, 12);
    let rejected = rig
        .broker
        .prints()
        .last()
        .expect("the retried print command was sent")
        .clone();
    rig.broker.send(&json!({"print":{"command":"project_file","sequence_id":rejected["sequence_id"],"result":"fail"}}));
    rig.start_phase("rejected");
    retry(&rig, &job);
    until(|| rig.broker.prints().len() == 3, 12);
    rig.start_phase("unknown");
    until(|| rig.broker.requests().len() == 3, 12);
    assert_eq!(
        rig.broker.prints().len(),
        3,
        "reconnect after an unknown start does not resend the print command"
    );
    rig.idle();
    rig.send(
        json!({"type":"retry","expected_job":job["id"],"cleared":false}),
        409,
    );
    rig.report("FAILED");
    until(|| rig.queue()["allowed"]["discard"] == true, 12);
    rig.discard();
    rig.idle();
    let mut settings = printer_settings(&rig.get("/api/printers/p1"));
    settings["ftps_port"] = json!(wrong.port);
    let requests = rig.broker.requests().len();
    rig.put("/api/printers/p1", &settings, 200);
    until(|| rig.broker.requests().len() > requests, 12);
    rig.idle();
    job = rig.add(3);
    rig.next(&job, 200);
    rig.start_phase("upload_failed");
    assert!(
        wrong.tls_failures.load(Ordering::SeqCst) > 0,
        "FTPS with the wrong certificate is rejected"
    );
    assert!(
        wrong.uploads().is_empty(),
        "nothing is uploaded to an untrusted FTPS server"
    );
    assert_eq!(
        rig.broker.prints().len(),
        3,
        "a failed upload does not send a print command"
    );
    rig.check();
}
#[test]
fn print_start_v1() {
    printer_start("v1");
}
#[test]
fn print_start_v3() {
    printer_start("v3");
}

#[test]
fn delayed_handshake_and_connack_sync_on_first_attempt() {
    let mut rig = Rig::new("mqtt-delayed-handshake");
    *rig.broker
        .tls_delay
        .lock()
        .expect("tls_delay mutex is not poisoned") = Duration::from_millis(1500);
    *rig.broker
        .connack_delay
        .lock()
        .expect("connack_delay mutex is not poisoned") = Duration::from_millis(200);
    *rig.broker
        .pushall_reply
        .lock()
        .expect("pushall_reply mutex is not poisoned") =
        Some(serde_json::to_vec(&rig.full).expect("full report serializes to JSON"));
    rig.launch();
    until(
        || rig.get("/api/printer/status")["ready_to_print"] == true,
        12,
    );
    let diag = rig.get("/api/printers/p1/diagnostics");
    assert_eq!(
        rig.broker.accepts.load(Ordering::SeqCst),
        1,
        "delayed TLS handshake and CONNACK must connect on the first attempt"
    );
    assert!(
        diag["connection"]["disconnect_reason"].is_null(),
        "first connection must not disconnect or time out: {diag}"
    );
    assert_eq!(
        diag["connection"]["failures"], 0,
        "no connection failures should be recorded"
    );
    rig.check();
}

#[test]
fn unresponsive_broker_times_out_and_keeps_reconnecting() {
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    };

    let listener = TcpListener::bind("127.0.0.1:0").expect("unresponsive listener binds");
    listener
        .set_nonblocking(true)
        .expect("unresponsive listener becomes nonblocking");
    let port = listener
        .local_addr()
        .expect("unresponsive listener has a local address")
        .port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicBool::new(false));
    let accepts_bg = accepts.clone();
    let stopped_bg = stopped.clone();
    let server = thread::spawn(move || {
        let mut held = Vec::new();
        while !stopped_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    accepts_bg.fetch_add(1, Ordering::SeqCst);
                    // Hold the socket open without replying so the client hits connection_timeout.
                    held.push(stream);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });

    let mut rig = Rig::new("mqtt-connect-timeout");
    rig.env.insert("P1_MQTT_PORT".into(), port.to_string());
    rig.launch();
    until(|| accepts.load(Ordering::SeqCst) >= 1, 10);
    until(
        || rig.get("/api/printers/p1/diagnostics")["connection"]["disconnect_reason"] == "timeout",
        15,
    );
    let diag = rig.get("/api/printers/p1/diagnostics");
    assert_eq!(
        diag["connection"]["state"], "disconnected",
        "timed-out connection reports disconnected"
    );
    assert!(
        diag["connection"]["failures"].as_u64().unwrap_or(0) >= 1,
        "timeout increments failure counter: {diag}"
    );
    until(|| accepts.load(Ordering::SeqCst) >= 2, 12);
    rig.stop(false);
    stopped.store(true, Ordering::SeqCst);
    server.join().expect("unresponsive listener thread exits");
    rig.check();
}

#[test]
fn missed_initial_pushall_retries_and_unanswered_sync_reconnects() {
    let mut rig = Rig::new("mqtt-pushall-retry-and-timeout");
    rig.broker.ignore_pushalls.store(1, Ordering::SeqCst);
    *rig.broker
        .pushall_reply
        .lock()
        .expect("pushall_reply mutex is not poisoned") =
        Some(serde_json::to_vec(&rig.full).expect("full report serializes to JSON"));
    rig.launch();
    assert_eq!(
        rig.get("/api/printer/status")["synchronized"],
        false,
        "ignoring the first pushall keeps the printer unsynchronized initially"
    );
    until(
        || rig.get("/api/printer/status")["ready_to_print"] == true,
        12,
    );
    assert_eq!(
        rig.broker.requests().len(),
        2,
        "second pushall retry synchronizes within seconds instead of waiting 5 minutes"
    );
    let diag = rig.get("/api/printers/p1/diagnostics");
    assert_eq!(
        diag["observation"]["snapshot_request"]["trigger"], "refresh",
        "automatic retry records the refresh trigger"
    );

    // Now stop answering pushall entirely across a reconnect and verify sync_timeout reconnects.
    *rig.broker
        .pushall_reply
        .lock()
        .expect("pushall_reply mutex is not poisoned") = None;
    let accepts_before_disconnect = rig.broker.accepts.load(Ordering::SeqCst);
    let requests_before_disconnect = rig.broker.requests().len();
    rig.broker.action(Action::Disconnect);
    until(
        || {
            rig.broker.accepts.load(Ordering::SeqCst) > accepts_before_disconnect
                && rig.broker.requests().len() > requests_before_disconnect
        },
        15,
    );
    let accepts_after_reconnect = rig.broker.accepts.load(Ordering::SeqCst);
    let requests_after_reconnect = rig.broker.requests().len();
    until(
        || {
            rig.get("/api/printers/p1/diagnostics")["connection"]["disconnect_reason"]
                == "sync_timeout"
        },
        30,
    );
    assert!(
        rig.broker.requests().len() >= requests_after_reconnect + 2,
        "unsynchronized connection retries pushall multiple times before sync_timeout"
    );

    // Restore responses so the subsequent reconnect synchronizes cleanly.
    *rig.broker
        .pushall_reply
        .lock()
        .expect("pushall_reply mutex is not poisoned") =
        Some(serde_json::to_vec(&rig.full).expect("full report serializes to JSON"));
    until(
        || rig.broker.accepts.load(Ordering::SeqCst) > accepts_after_reconnect,
        15,
    );
    until(
        || rig.get("/api/printer/status")["ready_to_print"] == true,
        12,
    );
    rig.check();
}

mod codec {
    use crate::common::wire::*;
    use std::io;

    #[test]
    fn mqtt_lengths_and_truncated_input() {
        assert_eq!(packet(0xc0, &[]), [0xc0, 0]);
        assert_eq!(packet(0x30, &[42; 128])[..3], [0x30, 0x80, 1]);
        assert_eq!(
            read_packet(&mut &[0x30, 3, 7, 8, 9][..]).unwrap(),
            (0x30, vec![7, 8, 9])
        );
        assert_eq!(
            read_packet(&mut &[0x30, 3, 7][..]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(read_packet(&mut &[0x30, 0xff, 0xff, 0xff, 0xff, 0][..]).is_err());
        assert!(read_packet(&mut &[0x30, 0xff, 0xff, 0x7f][..]).is_err());
    }
}

fn no_secret_files(path: &std::path::Path) {
    for entry in std::fs::read_dir(path).expect("store directory is readable") {
        let path = entry.expect("store directory entry is readable").path();
        if path.is_dir() {
            no_secret_files(&path);
        } else if path.file_name().expect("store file has a name") != "orca.sqlite3"
            && !path
                .file_name()
                .expect("store file has a name")
                .to_string_lossy()
                .starts_with("orca.sqlite3-")
        {
            let bytes = std::fs::read(&path).expect("store file is readable");
            assert!(
                !bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()),
                "{} contains the printer access code",
                path.display()
            );
        }
    }
}
