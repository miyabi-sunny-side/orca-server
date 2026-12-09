//! Loopback-only protocol peers. Synthetic certificates and isolated request queues.
use super::wire::{packet, read_packet};
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    sign::{CertifiedKey, SingleCertAndKey},
};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub const SERIAL: &str = "TESTP1SERIAL";
pub const SECRET: &str = "isolated-test-access-code";
type Tls = StreamOwned<ServerConnection, TcpStream>;
pub fn certificate(root: &Path, name: &str, version: &str) {
    let mut command = Command::new("openssl");
    command.args(["req", "-config", "/dev/null", "-x509", "-newkey"]);
    if version == "v1" {
        command.arg("rsa:2048");
        let help = Command::new("openssl")
            .args(["req", "-help"])
            .output()
            .expect("openssl runs");
        if String::from_utf8_lossy(&help.stderr).contains("-x509v1") {
            command.arg("-x509v1");
        }
    } else {
        command.args([
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-addext",
            "subjectAltName=DNS:isolated-printer",
        ]);
    }
    let output = command
        .args([
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=isolated-printer",
            "-keyout",
        ])
        .arg(root.join(format!("{name}.key")))
        .arg("-out")
        .arg(root.join(format!("{name}.pem")))
        .output()
        .expect("openssl runs");
    assert!(
        output.status.success(),
        "openssl: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let info = Command::new("openssl")
        .args(["x509", "-in"])
        .arg(root.join(format!("{name}.pem")))
        .args(["-noout", "-text"])
        .output()
        .expect("openssl runs");
    assert!(
        info.status.success(),
        "openssl x509: {}",
        String::from_utf8_lossy(&info.stderr)
    );
    assert!(
        String::from_utf8_lossy(&info.stdout).contains(&format!("Version: {} (", &version[1..])),
        "certificate is X.509 {version}"
    );
}
pub fn config(cert: &Path, key: &Path) -> Arc<ServerConfig> {
    let provider = rustls::crypto::ring::default_provider();
    let certs = CertificateDer::pem_file_iter(cert)
        .expect("certificate PEM is readable")
        .collect::<Result<Vec<_>, _>>()
        .expect("certificate PEM is valid");
    let key = provider
        .key_provider
        .load_private_key(PrivateKeyDer::from_pem_file(key).expect("private key PEM is readable"))
        .expect("private key is supported");
    // Synthetic v1 peers need the same signed handshake as a printer, without WebPKI's v3-only certificate parser.
    let resolver = SingleCertAndKey::from(CertifiedKey::new(certs, key));
    Arc::new(
        ServerConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS12])
            .expect("TLS 1.2 is supported")
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(resolver)),
    )
}
pub fn tls(raw: TcpStream, config: &Arc<ServerConfig>) -> io::Result<Tls> {
    raw.set_read_timeout(Some(Duration::from_secs(2)))?;
    raw.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut stream = StreamOwned::new(
        ServerConnection::new(config.clone()).expect("TLS server connection builds"),
        raw,
    );
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    Ok(stream)
}
fn normal_end(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::TimedOut
            | io::ErrorKind::WouldBlock
    )
}
#[derive(Default)]
pub struct Records {
    pub requests: Vec<Value>,
    pub prints: Vec<Value>,
    pub options: Vec<Value>,
    pub uploads: Vec<String>,
    pub contents: Vec<Vec<u8>>,
    pub errors: Vec<String>,
    /// Operator controls (pause, light, temperature…) as received.
    pub controls: Vec<Value>,
    /// Stored files by absolute path, as `LIST`/`RETR`/`DELE` see them.
    pub files: std::collections::BTreeMap<String, Vec<u8>>,
}
pub enum Action {
    Disconnect,
    InvalidLogin,
    Report(Vec<u8>, bool, String),
    Fail,
    Wait,
}
pub struct Peer {
    pub port: u16,
    pub records: Arc<Mutex<Records>>,
    pub actions: Sender<Action>,
    pub accepts: Arc<AtomicUsize>,
    pub tls_failures: Arc<AtomicUsize>,
    pub tls_delay: Arc<Mutex<Duration>>,
    pub connack_delay: Arc<Mutex<Duration>>,
    pub ignore_pushalls: Arc<AtomicUsize>,
    pub received: Arc<AtomicBool>,
    pub allow_options: Arc<AtomicBool>,
    pub gate: Arc<AtomicBool>,
    /// When set, every `pushall` is answered with this report, as a printer does.
    pub pushall_reply: Arc<Mutex<Option<Vec<u8>>>>,
    /// The `result` answered to every operator control; `None` leaves controls unanswered.
    pub control_reply: Arc<Mutex<Option<String>>>,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    serial: String,
}
impl Peer {
    pub fn broker(root: &Path, name: &str, serial: &str) -> Self {
        Self::start(root, name, serial, false)
    }
    pub fn ftps(root: &Path, name: &str) -> Self {
        Self::start(root, name, SERIAL, true)
    }
    fn start(root: &Path, name: &str, serial: &str, ftp: bool) -> Self {
        let config = config(
            &root.join(format!("{name}.pem")),
            &root.join(format!("{name}.key")),
        );
        let socket = TcpListener::bind("127.0.0.1:0").expect("loopback listener binds");
        socket
            .set_nonblocking(true)
            .expect("listener becomes nonblocking");
        let (actions, rx) = mpsc::channel();
        let mut peer = Self {
            port: socket
                .local_addr()
                .expect("listener has a local address")
                .port(),
            records: Arc::default(),
            actions,
            accepts: Arc::default(),
            tls_failures: Arc::default(),
            tls_delay: Arc::new(Mutex::new(Duration::ZERO)),
            connack_delay: Arc::new(Mutex::new(Duration::ZERO)),
            ignore_pushalls: Arc::default(),
            received: Arc::default(),
            allow_options: Arc::default(),
            gate: Arc::default(),
            pushall_reply: Arc::default(),
            control_reply: Arc::new(Mutex::new(Some("success".into()))),
            stopped: Arc::default(),
            thread: None,
            serial: serial.to_owned(),
        };
        let shared = PeerShared {
            records: peer.records.clone(),
            stopped: peer.stopped.clone(),
            accepts: peer.accepts.clone(),
            failures: peer.tls_failures.clone(),
            tls_delay: peer.tls_delay.clone(),
            connack_delay: peer.connack_delay.clone(),
            ignore_pushalls: peer.ignore_pushalls.clone(),
            received: peer.received.clone(),
            gate: peer.gate.clone(),
            serial: serial.to_owned(),
            allow_options: peer.allow_options.clone(),
            pushall_reply: peer.pushall_reply.clone(),
            control_reply: peer.control_reply.clone(),
        };
        peer.thread = Some(thread::spawn(move || {
            serve_peer(&socket, &config, ftp, &rx, &shared);
        }));
        peer
    }
    pub fn send(&self, value: &Value) {
        self.report(
            serde_json::to_vec(value).expect("report is serializable"),
            false,
            None,
        );
    }
    pub fn report(&self, bytes: Vec<u8>, retained: bool, topic: Option<&str>) {
        self.actions
            .send(Action::Report(
                bytes,
                retained,
                topic.map_or_else(|| format!("device/{}/report", self.serial), str::to_owned),
            ))
            .expect("peer action channel is open");
    }
    pub fn action(&self, action: Action) {
        self.actions
            .send(action)
            .expect("peer action channel is open");
    }
    pub fn requests(&self) -> Vec<Value> {
        self.records
            .lock()
            .expect("peer records mutex is not poisoned")
            .requests
            .clone()
    }
    pub fn prints(&self) -> Vec<Value> {
        self.records
            .lock()
            .expect("peer records mutex is not poisoned")
            .prints
            .clone()
    }
    pub fn uploads(&self) -> Vec<String> {
        self.records
            .lock()
            .expect("peer records mutex is not poisoned")
            .uploads
            .clone()
    }
    pub fn contents(&self) -> Vec<Vec<u8>> {
        self.records
            .lock()
            .expect("peer records mutex is not poisoned")
            .contents
            .clone()
    }
    pub fn release(&self) {
        self.gate.store(true, Ordering::SeqCst);
    }
    pub fn reset_gate(&self) {
        self.gate.store(false, Ordering::SeqCst);
        self.received.store(false, Ordering::SeqCst);
    }
    pub fn check(&self) {
        let seen = self
            .records
            .lock()
            .expect("peer records mutex is not poisoned");
        assert!(seen.errors.is_empty(), "{:?}", seen.errors);
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.release();
        if let Some(handle) = self.thread.take() {
            let joined = handle.join();
            if !thread::panicking() {
                assert!(joined.is_ok(), "protocol peer panicked");
                self.check();
            }
        }
    }
}
struct PeerShared {
    records: Arc<Mutex<Records>>,
    stopped: Arc<AtomicBool>,
    accepts: Arc<AtomicUsize>,
    failures: Arc<AtomicUsize>,
    tls_delay: Arc<Mutex<Duration>>,
    connack_delay: Arc<Mutex<Duration>>,
    ignore_pushalls: Arc<AtomicUsize>,
    received: Arc<AtomicBool>,
    gate: Arc<AtomicBool>,
    serial: String,
    allow_options: Arc<AtomicBool>,
    pushall_reply: Arc<Mutex<Option<Vec<u8>>>>,
    control_reply: Arc<Mutex<Option<String>>>,
}
fn serve_peer(
    socket: &TcpListener,
    config: &Arc<ServerConfig>,
    ftp: bool,
    rx: &Receiver<Action>,
    shared: &PeerShared,
) {
    while !shared.stopped.load(Ordering::SeqCst) {
        match socket.accept() {
            Ok((raw, _)) => {
                shared.accepts.fetch_add(1, Ordering::SeqCst);
                let delay = *shared
                    .tls_delay
                    .lock()
                    .expect("tls_delay mutex is not poisoned");
                if !sleep_while_running(delay, &shared.stopped) {
                    break;
                }
                let Ok(mut stream) = tls(raw, config) else {
                    shared.failures.fetch_add(1, Ordering::SeqCst);
                    continue;
                };
                let outcome = if ftp {
                    ftp_session(
                        &mut stream,
                        config,
                        rx,
                        &shared.records,
                        &shared.stopped,
                        &shared.received,
                        &shared.gate,
                    )
                } else {
                    mqtt_session(&mut stream, rx, shared)
                };
                if let Err(e) = outcome
                    && !normal_end(&e)
                {
                    shared
                        .records
                        .lock()
                        .expect("peer records mutex is not poisoned")
                        .errors
                        .push(e.to_string());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                shared
                    .records
                    .lock()
                    .expect("peer records mutex is not poisoned")
                    .errors
                    .push(e.to_string());
                break;
            }
        }
    }
}
fn sleep_while_running(duration: Duration, stopped: &AtomicBool) -> bool {
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        if stopped.load(Ordering::SeqCst) {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    !stopped.load(Ordering::SeqCst)
}
fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}
fn mqtt_handshake(peer: &mut Tls, shared: &PeerShared) -> io::Result<Option<(Vec<u8>, String)>> {
    let (header, login) = read_packet(peer)?;
    if header != 0x10
        || !login.windows(4).any(|w| w == b"bblp")
        || !login.windows(SECRET.len()).any(|w| w == SECRET.as_bytes())
        || login.get(7).is_none_or(|v| v & 2 == 0)
    {
        return Err(invalid("unexpected MQTT login"));
    }
    let delay = *shared
        .connack_delay
        .lock()
        .expect("connack_delay mutex is not poisoned");
    if !sleep_while_running(delay, &shared.stopped) {
        return Ok(None);
    }
    peer.write_all(&[0x20, 2, 0, 0])?;
    let (header, body) = read_packet(peer)?;
    let report = format!("device/{}/report", shared.serial);
    if header != 0x82
        || body.len() < 2
        || !body.windows(report.len()).any(|w| w == report.as_bytes())
    {
        return Err(invalid("unexpected MQTT subscription"));
    }
    peer.write_all(&[0x90, 3, body[0], body[1], 0])?;
    peer.sock
        .set_read_timeout(Some(Duration::from_millis(50)))?;
    Ok(Some((login, report)))
}
fn mqtt_session(peer: &mut Tls, actions: &Receiver<Action>, shared: &PeerShared) -> io::Result<()> {
    let Some((login, report)) = mqtt_handshake(peer, shared)? else {
        return Ok(());
    };
    let serial = shared.serial.as_str();
    let records = &shared.records;
    let stopped = &shared.stopped;
    let allow_options = &shared.allow_options;
    let ignore_pushalls = &shared.ignore_pushalls;
    let pushall_reply = &shared.pushall_reply;
    let control_reply = &shared.control_reply;
    while !stopped.load(Ordering::SeqCst) {
        match actions.try_recv() {
            Ok(Action::Disconnect) => return Ok(()),
            Ok(Action::InvalidLogin) => peer.write_all(&packet(0x10, &login))?,
            Ok(Action::Report(value, retained, topic)) => {
                let length = u16::try_from(topic.len()).expect("MQTT topic fits in u16");
                let mut body = length.to_be_bytes().to_vec();
                body.extend(topic.as_bytes());
                body.extend(value);
                peer.write_all(&packet(if retained { 0x31 } else { 0x30 }, &body))?;
            }
            _ => {}
        }
        let (header, body) = match read_packet(peer) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            other => other?,
        };
        if header == 0xc0 {
            peer.write_all(&[0xd0, 0])?;
            continue;
        }
        if header != 0x30 || body.len() < 2 {
            return Err(invalid("only non-retained QoS0 request allowed"));
        }
        let length = usize::from(u16::from_be_bytes([body[0], body[1]]));
        if body.get(2..2 + length) != Some(format!("device/{serial}/request").as_bytes()) {
            return Err(invalid("request topic mismatch"));
        }
        let value: Value =
            serde_json::from_slice(&body[2 + length..]).map_err(|_| invalid("request JSON"))?;
        let mut seen = records.lock().expect("peer records mutex is not poisoned");
        if value.get("pushing").is_some() {
            if value["pushing"]["command"] != "pushall"
                || value["pushing"]["version"] != 1
                || value["pushing"]["push_target"] != 1
            {
                return Err(invalid("invalid pushall"));
            }
            seen.requests.push(value);
            let ignored = ignore_pushalls
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok();
            if !ignored
                && let Some(reply) = pushall_reply.lock().expect("mutex is not poisoned").clone()
            {
                publish(peer, &report, &reply)?;
            }
        } else if value["print"]["command"] == "print_option"
            && allow_options.load(Ordering::SeqCst)
        {
            let fields = value["print"]
                .as_object()
                .ok_or_else(|| invalid("invalid print option"))?;
            if fields.len() != 3
                || !fields.contains_key("sequence_id")
                || !value["print"]["auto_switch_filament"].is_boolean()
            {
                return Err(invalid("invalid print option fields"));
            }
            seen.options.push(value);
        } else if let Some((section, command)) = control(&value) {
            seen.controls.push(value.clone());
            if let Some(result) = control_reply.lock().expect("mutex is not poisoned").clone() {
                let answer = answer(&value, section, &command, &result, serial);
                let answer = serde_json::to_vec(&answer).expect("control answer is serializable");
                publish(peer, &report, &answer)?;
            }
        } else {
            if value["print"]["command"] != "project_file" {
                return Err(invalid("unexpected print command"));
            }
            seen.prints.push(value["print"].clone());
        }
    }
    Ok(())
}
/// A LAN camera that checks each login and answers it with `reply`, as the P1S does on port 6000.
/// Returns the port and the received logins.
pub fn camera(root: &Path, reply: Vec<u8>) -> (u16, mpsc::Receiver<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener binds");
    let port = listener
        .local_addr()
        .expect("listener has a local address")
        .port();
    let config = config(&root.join("trusted.pem"), &root.join("trusted.key"));
    let (logins, received) = mpsc::channel();
    thread::spawn(move || {
        for raw in listener.incoming() {
            let Ok(mut stream) = tls(raw.expect("camera connection is accepted"), &config) else {
                continue;
            };
            let mut login = vec![0u8; 80];
            if stream.read_exact(&mut login).is_ok() {
                let _ = logins.send(login);
                let _ = stream.write_all(&reply);
                let _ = stream.flush();
            }
        }
    });
    (port, received)
}
/// One camera frame: the 16-byte header announcing the image size, then the image.
pub fn frame(image: &[u8]) -> Vec<u8> {
    let mut frame = u32::try_from(image.len())
        .expect("camera image fits in u32")
        .to_le_bytes()
        .to_vec();
    frame.extend([0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    frame.extend(image);
    frame
}
/// Wait for the passive data connection and require the control session's TLS to be reused.
fn accept_data(
    listener: Option<&TcpListener>,
    config: &Arc<ServerConfig>,
    stopped: &AtomicBool,
) -> io::Result<Tls> {
    let listener = listener.ok_or_else(|| invalid("no passive listener"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let raw = loop {
        match listener.accept() {
            Ok((raw, _)) => break raw,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    && std::time::Instant::now() < deadline
                    && !stopped.load(Ordering::SeqCst) =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    };
    let data = tls(raw, config)?;
    if data.conn.handshake_kind() != Some(rustls::HandshakeKind::Resumed) {
        return Err(invalid("FTPS data TLS session was not reused"));
    }
    Ok(data)
}
/// A directory listing (POSIX `ls -l` lines) or a file's bytes from the stored files.
fn storage(records: &Mutex<Records>, command: &str, arg: &str) -> Option<Vec<u8>> {
    use std::fmt::Write as _;
    let files = &records
        .lock()
        .expect("peer records mutex is not poisoned")
        .files;
    if command == "RETR" {
        return files.get(arg).cloned();
    }
    let dir = if arg == "/" {
        String::new()
    } else {
        arg.trim_end_matches('/').to_owned()
    };
    let mut lines = String::new();
    let mut dirs = std::collections::BTreeSet::new();
    for (path, bytes) in files {
        let Some(rest) = path.strip_prefix(&format!("{dir}/")) else {
            continue;
        };
        match rest.split_once('/') {
            Some((sub, _)) => {
                dirs.insert(sub.to_owned());
            }
            None => {
                let _ = write!(
                    lines,
                    "-rw-r--r-- 1 root root {} Oct 03 12:30 {rest}\r\n",
                    bytes.len()
                );
            }
        }
    }
    for sub in dirs {
        let _ = write!(lines, "drwxr-xr-x 2 root root 4096 Oct 03 12:30 {sub}\r\n");
    }
    Some(lines.into_bytes())
}
/// The printer's reply to a control; `get_version` answers with its modules.
fn answer(value: &Value, section: &str, command: &str, result: &str, serial: &str) -> Value {
    let sequence = &value[section]["sequence_id"];
    if section == "info" {
        json!({"info":{"command":command,"sequence_id":sequence,
            "module":[{"name":"ota","sw_ver":"01.08.02.00","hw_ver":"","sn":serial}]}})
    } else {
        json!({section:{"command":command,"sequence_id":sequence,"result":result}})
    }
}
fn publish(peer: &mut Tls, topic: &str, payload: &[u8]) -> io::Result<()> {
    let mut body = u16::try_from(topic.len())
        .expect("MQTT topic fits in u16")
        .to_be_bytes()
        .to_vec();
    body.extend(topic.as_bytes());
    body.extend(payload);
    peer.write_all(&packet(0x30, &body))
}
/// An operator control as `BambuStudio` sends it: its section and command. The AMS auto refill
/// option keeps its own guarded path above.
fn control(value: &Value) -> Option<(&'static str, String)> {
    const COMMANDS: [&str; 16] = [
        "pause",
        "resume",
        "stop",
        "print_speed",
        "gcode_line",
        "ams_change_filament",
        "ams_filament_setting",
        "ams_control",
        "print_option",
        "ams_user_setting",
        "calibration",
        "skip_objects",
        "clean_print_error",
        "ledctrl",
        "ipcam_record_set",
        "ipcam_timelapse",
    ];
    ["print", "system", "camera", "info"]
        .into_iter()
        .find_map(|section| {
            let command = value.get(section)?["command"].as_str()?;
            let known = COMMANDS.contains(&command) || command == "get_version";
            (known && value[section].get("auto_switch_filament").is_none())
                .then(|| (section, command.to_owned()))
        })
}
fn ftp_session(
    peer: &mut Tls,
    config: &Arc<ServerConfig>,
    actions: &Receiver<Action>,
    records: &Mutex<Records>,
    stopped: &AtomicBool,
    received: &AtomicBool,
    gate: &AtomicBool,
) -> io::Result<()> {
    peer.write_all(b"220 isolated peer ready\r\n")?;
    let mut reader = BufReader::new(peer);
    let mut listener = None;
    while !stopped.load(Ordering::SeqCst) {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.len() > 4096 {
            return Err(invalid("oversized FTP command"));
        }
        let (command, arg) = line
            .trim_end_matches(['\r', '\n'])
            .split_once(' ')
            .unwrap_or((line.trim(), ""));
        let reply: &[u8] = match command {
            "USER" if arg == "bblp" => b"331 password required\r\n",
            "PASS" if arg == SECRET => b"230 logged in\r\n",
            "PBSZ" if arg == "0" => b"200 ok\r\n",
            "PROT" if arg == "P" => b"200 ok\r\n",
            "TYPE" if arg == "I" => b"200 ok\r\n",
            "PASV" => {
                let socket = TcpListener::bind("127.0.0.1:0")?;
                socket.set_nonblocking(true)?;
                let port = socket.local_addr()?.port();
                listener = Some(socket);
                reader.get_mut().write_all(
                    format!(
                        "227 Passive (203,0,113,22,{},{})\r\n",
                        port / 256,
                        port % 256
                    )
                    .as_bytes(),
                )?;
                continue;
            }
            "STOR" => {
                if !arg.starts_with("orca-") || !arg.ends_with(".gcode.3mf") || arg.contains('/') {
                    return Err(invalid("unexpected upload name"));
                }
                reader.get_mut().write_all(b"150 send data\r\n")?;
                let mut data = accept_data(listener.as_ref(), config, stopped)?;
                let mut content = Vec::new();
                data.read_to_end(&mut content)?;
                {
                    let mut seen = records.lock().expect("peer records mutex is not poisoned");
                    seen.files.insert(format!("/{arg}"), content.clone());
                    seen.contents.push(content);
                    seen.uploads.push(arg.to_owned());
                }
                let action = actions.try_recv().ok();
                if matches!(action, Some(Action::Wait)) {
                    received.store(true, Ordering::SeqCst);
                    let deadline = std::time::Instant::now() + Duration::from_secs(10);
                    while !gate.load(Ordering::SeqCst) && !stopped.load(Ordering::SeqCst) {
                        if std::time::Instant::now() > deadline {
                            return Err(invalid("FTPS gate timed out"));
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                if matches!(action, Some(Action::Fail)) {
                    reader
                        .get_mut()
                        .write_all(format!("550 {SECRET}\r\n").as_bytes())?;
                    continue;
                }
                b"226 transfer complete\r\n"
            }
            "LIST" | "RETR" => {
                let body = storage(records, command, arg);
                let Some(body) = body else {
                    reader.get_mut().write_all(b"550 not found\r\n")?;
                    continue;
                };
                reader.get_mut().write_all(b"150 sending\r\n")?;
                let mut data = accept_data(listener.as_ref(), config, stopped)?;
                data.write_all(&body)?;
                data.conn.send_close_notify();
                data.flush()?;
                drop(data);
                b"226 transfer complete\r\n"
            }
            "DELE" => {
                let mut seen = records.lock().expect("peer records mutex is not poisoned");
                if seen.files.remove(arg).is_some() {
                    b"250 deleted\r\n"
                } else {
                    b"550 not found\r\n"
                }
            }
            "QUIT" => {
                reader.get_mut().write_all(b"221 bye\r\n")?;
                return Ok(());
            }
            _ => return Err(invalid("unexpected FTP command")),
        };
        reader.get_mut().write_all(reply)?;
    }
    Ok(())
}
