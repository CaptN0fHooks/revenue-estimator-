//! Revenue Estimator: desktop hub (Windows 11).
//!
//! * Keeps the master copy of your shifts in %APPDATA%\RevenueEstimator\store.json
//! * Serves the app to this PC at http://localhost:8080 (the "desktop app")
//! * Serves the same app to your phone (Android or iPhone) over HTTPS on your home Wi-Fi at
//!   https://revenue-estimator.local:8443 (plus the PC's IP address as a fallback).
//!   The phone keeps working offline and syncs whenever it can reach this PC.
//! * Nothing goes to the internet. Only your paired phone (pairing code) can sync.

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Extension, Path, Query, State},
    http::{header, HeaderMap, StatusCode, Uri},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use hyper_util::{rt::TokioIo, server::conn::auto::Builder as ConnBuilder, service::TowerToHyperService};
use rand::Rng;
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{Duration as StdDuration, Instant},
};
use tokio::{net::TcpListener, sync::Mutex};
use wage_core::{
    merge,
    paystub::{merge_records, PaystubRecord},
    Settings, Shift,
};

const HTTP_PORT: u16 = 8080;
const HTTPS_PORT: u16 = 8443;
const MDNS_HOST: &str = "revenue-estimator.local";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Sync bodies carry every shift and paystub record: allow years of history.
const SYNC_LIMIT: usize = 16 * 1024 * 1024;
const UPLOAD_LIMIT: usize = 25 * 1024 * 1024;
/// Failed pairing attempts allowed per address before a cool-down.
const MAX_FAILS: u32 = 10;
const LOCKOUT: StdDuration = StdDuration::from_secs(10 * 60);
/// Daily copies of store.json kept in backups/.
const BACKUPS_KEPT: usize = 30;

#[derive(RustEmbed)]
#[folder = "../web/"]
struct Web;

// ------------------------------------------------------------------ storage

#[derive(Serialize, Deserialize, Clone)]
struct Store {
    settings: Settings,
    settings_updated_at: i64,
    shifts: Vec<Shift>,
    pairing_code: String,
    /// Uploaded paystubs (values read from the PDF or typed in); files live in paystubs/
    #[serde(default)]
    paystubs: Vec<PaystubRecord>,
}

struct AppState {
    store: Mutex<Store>,
    path: PathBuf,
    photos_dir: PathBuf,
    paystubs_dir: PathBuf,
    ca_der: Vec<u8>,
    ca_fingerprint: String,
    lan_ips: Vec<IpAddr>,
    /// Failed pairing-code attempts per address: (count, first failure).
    fails: std::sync::Mutex<HashMap<IpAddr, (u32, Instant)>>,
}
type Shared = Arc<AppState>;

fn data_dir() -> PathBuf {
    let d = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("RevenueEstimator");
    std::fs::create_dir_all(&d).ok();
    d
}

fn new_code() -> String {
    // No look-alike characters (0/O, 1/I)
    const C: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut r = rand::rng();
    (0..8).map(|_| C[r.random_range(0..C.len())] as char).collect()
}

fn load_store(path: &PathBuf) -> Store {
    if let Ok(s) = std::fs::read_to_string(path) {
        if let Ok(st) = serde_json::from_str::<Store>(&s) {
            return st;
        }
        let bad = path.with_extension("corrupt.json");
        eprintln!("! store.json unreadable; kept a copy at {}", bad.display());
        std::fs::copy(path, bad).ok();
    }
    Store { settings: Settings::default(), settings_updated_at: 0, shifts: vec![], pairing_code: new_code(), paystubs: vec![] }
}

/// Write-then-rename (with fsync) so a crash or power cut never leaves a
/// half-written store. Errors are returned so a sync can report failure and the
/// phone keeps its copy.
fn save_store(path: &FsPath, s: &Store) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let json = serde_json::to_vec_pretty(s).map_err(std::io::Error::other)?;
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    backup_daily(path);
    Ok(())
}

/// Keep one copy of store.json per day in backups/, newest BACKUPS_KEPT days.
fn backup_daily(path: &FsPath) {
    let Some(dir) = path.parent().map(|d| d.join("backups")) else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let today = dir.join(format!("store-{}.json", chrono::Local::now().format("%Y-%m-%d")));
    if !today.exists() {
        std::fs::copy(path, &today).ok();
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("store-") && n.ends_with(".json")))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    while files.len() > BACKUPS_KEPT {
        std::fs::remove_file(files.remove(0)).ok();
    }
}

// ------------------------------------------------------------------ certificates

/// A private certificate authority that lives only on this PC. You install its
/// certificate on your phone once; the PC then issues itself an HTTPS cert.
fn load_or_create_ca(dir: &FsPath) -> (rcgen::Certificate, rcgen::KeyPair) {
    use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, KeyUsagePurpose};
    let key_path = dir.join("ca.key.pem");
    let params_path = dir.join("ca.params.json");
    let key = std::fs::read_to_string(&key_path).ok().and_then(|p| KeyPair::from_pem(&p).ok()).unwrap_or_else(|| {
        let k = KeyPair::generate().expect("keygen");
        std::fs::write(&key_path, k.serialize_pem()).ok();
        k
    });
    // Fixed validity window, stored so the CA cert is byte-for-byte stable across restarts
    let (nb, na): (i64, i64) = std::fs::read_to_string(&params_path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let v = (now - 86_400, now + 10 * 365 * 86_400);
        std::fs::write(&params_path, serde_json::to_string(&v).unwrap()).ok();
        v
    });
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Revenue Estimator Home CA");
    dn.push(DnType::OrganizationName, "Revenue Estimator (this PC only)");
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    // The phone trusts this CA, so limit what it can vouch for: only local
    // names and private-network addresses. Even if the CA key on this PC were
    // stolen, it couldn't be used to impersonate a real website to the phone.
    p.name_constraints = Some(name_constraints());
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    p.not_before = time::OffsetDateTime::from_unix_timestamp(nb).unwrap();
    p.not_after = time::OffsetDateTime::from_unix_timestamp(na).unwrap();
    p.serial_number = Some(rcgen::SerialNumber::from(vec![1, 7, 2, 6]));
    let cert = p.self_signed(&key).expect("ca cert");
    (cert, key)
}

fn name_constraints() -> rcgen::NameConstraints {
    use rcgen::{CidrSubnet, GeneralSubtree};
    rcgen::NameConstraints {
        permitted_subtrees: vec![
            GeneralSubtree::DnsName("local".into()),
            GeneralSubtree::DnsName("localhost".into()),
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([10, 0, 0, 0], 8)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([172, 16, 0, 0], 12)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([192, 168, 0, 0], 16)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([127, 0, 0, 0], 8)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([100, 64, 0, 0], 10)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([169, 254, 0, 0], 16)),
        ],
        excluded_subtrees: vec![],
    }
}

/// Inside the CA's name constraints (private, carrier-grade NAT, link-local, loopback).
/// A certificate naming any other address would be rejected by the phone.
fn permitted_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private() || v4.is_loopback() || v4.is_link_local() || (o[0] == 100 && (o[1] & 0xC0) == 64)
        }
        IpAddr::V6(_) => false,
    }
}

/// SHA-256 fingerprint as shown by iOS ("AB 12 ..."), to check the right certificate was installed.
fn fingerprint(der: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, der).as_ref().iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

fn server_cert(ca: &rcgen::Certificate, ca_key: &rcgen::KeyPair, ips: &[IpAddr]) -> (Vec<u8>, Vec<u8>) {
    use rcgen::{CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair, SanType};
    let mut names = vec![MDNS_HOST.to_string(), "localhost".to_string()];
    if let Ok(h) = hostname::get() {
        let h = h.to_string_lossy().to_lowercase();
        // only names inside the CA's constraints (*.local, localhost)
        if !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            names.push(format!("{h}.local"));
        }
    }
    let mut p = CertificateParams::new(names).expect("names");
    for ip in ips.iter().copied().filter(permitted_ip).chain([IpAddr::V4(Ipv4Addr::LOCALHOST)]) {
        p.subject_alt_names.push(SanType::IpAddress(ip));
    }
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, MDNS_HOST);
    p.distinguished_name = dn;
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    // Apple requires TLS server certs to be valid 825 days or less
    let now = time::OffsetDateTime::now_utc();
    p.not_before = now - time::Duration::days(1);
    p.not_after = now + time::Duration::days(397);
    let key = KeyPair::generate().expect("keygen");
    let cert = p.signed_by(&key, ca, ca_key).expect("sign");
    (cert.der().to_vec(), key.serialize_der())
}

// ------------------------------------------------------------------ access control

#[derive(Clone, Copy)]
struct Peer {
    ip: IpAddr,
    tls: bool,
}
impl Peer {
    fn local(&self) -> bool {
        self.ip.is_loopback()
    }
}

/// Loopback requests are trusted only if addressed to localhost, which blocks
/// "DNS rebinding" tricks where a website points its own name at 127.0.0.1.
fn local_host_header(headers: &HeaderMap) -> bool {
    let h = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let name = h.rsplit_once(':').map(|(n, _)| n).unwrap_or(h);
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

/// Blocks cross-site requests (CSRF): another website open in the PC's browser
/// can send requests to localhost, but the browser labels them with its Origin
/// and Sec-Fetch-Site, which must say the request came from this app.
fn same_origin(headers: &HeaderMap) -> bool {
    let site_ok = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()).is_none_or(|v| v == "same-origin" || v == "none");
    let origin_ok = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()).is_none_or(|o| {
        let rest = o.strip_prefix("http://").or_else(|| o.strip_prefix("https://")).unwrap_or("");
        let host = rest.rsplit_once(':').map(|(h, _)| h).unwrap_or(rest);
        matches!(host, "localhost" | "127.0.0.1" | "[::1]")
    });
    site_ok && origin_ok
}

/// This PC's own browser, using the app at http://localhost.
fn local_trusted(peer: &Peer, headers: &HeaderMap) -> bool {
    peer.local() && local_host_header(headers) && same_origin(headers)
}

/// Compare without leaking how many characters matched.
fn code_matches(given: &str, code: &str) -> bool {
    let (a, b) = (given.trim().to_ascii_uppercase(), code.to_ascii_uppercase());
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

enum Access {
    Ok,
    Denied,
    /// Too many wrong pairing codes from this address recently.
    Locked,
}

fn check_access(st: &AppState, peer: &Peer, headers: &HeaderMap, store: &Store) -> Access {
    if local_trusted(peer, headers) {
        return Access::Ok;
    }
    if !peer.tls {
        return Access::Denied;
    }
    let mut fails = st.fails.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((n, since)) = fails.get(&peer.ip).copied() {
        if since.elapsed() > LOCKOUT {
            fails.remove(&peer.ip);
        } else if n >= MAX_FAILS {
            return Access::Locked;
        }
    }
    let given = headers.get("x-pair-code").and_then(|v| v.to_str().ok()).unwrap_or("");
    if code_matches(given, &store.pairing_code) {
        fails.remove(&peer.ip);
        Access::Ok
    } else {
        let e = fails.entry(peer.ip).or_insert((0, Instant::now()));
        e.0 += 1;
        Access::Denied
    }
}

fn deny(a: Access) -> Option<Response> {
    match a {
        Access::Ok => None,
        Access::Denied => Some((StatusCode::UNAUTHORIZED, "pairing code missing or wrong").into_response()),
        Access::Locked => Some((StatusCode::TOO_MANY_REQUESTS, "too many wrong pairing codes; try again in 10 minutes").into_response()),
    }
}

// ------------------------------------------------------------------ handlers

#[derive(Deserialize)]
struct SyncIn {
    #[serde(default)]
    settings: Option<Settings>,
    #[serde(default)]
    settings_updated_at: i64,
    #[serde(default)]
    shifts: Vec<Shift>,
    #[serde(default)]
    paystubs: Vec<PaystubRecord>,
}

#[derive(Serialize)]
struct SyncOut {
    settings: Settings,
    settings_updated_at: i64,
    shifts: Vec<Shift>,
    paystubs: Vec<PaystubRecord>,
    server_time: i64,
}

async fn api_sync(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap, Json(inp): Json<SyncIn>) -> Response {
    let mut s = st.store.lock().await;
    if let Some(r) = deny(check_access(&st, &peer, &headers, &s)) {
        return r;
    }
    let before = s.shifts.len();
    s.shifts = merge(&s.shifts, &inp.shifts);
    s.paystubs = merge_records(&s.paystubs, &inp.paystubs);
    if let Some(cfg) = inp.settings {
        if inp.settings_updated_at > s.settings_updated_at {
            s.settings = cfg;
            s.settings_updated_at = inp.settings_updated_at;
        }
    }
    if let Err(e) = save_store(&st.path, &s) {
        eprintln!("! could not save {}: {e}", st.path.display());
        return (StatusCode::INTERNAL_SERVER_ERROR, "the PC couldn't save; your phone keeps its copy").into_response();
    }
    if !peer.local() {
        println!(
            "  synced with phone ({}): {} shifts on PC ({} new)",
            peer.ip,
            s.shifts.iter().filter(|x| !x.deleted).count(),
            s.shifts.len().saturating_sub(before)
        );
    }
    Json(SyncOut {
        settings: s.settings.clone(),
        settings_updated_at: s.settings_updated_at,
        shifts: s.shifts.clone(),
        paystubs: s.paystubs.clone(),
        server_time: chrono::Utc::now().timestamp_millis(),
    })
    .into_response()
}

async fn api_check(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> Response {
    let s = st.store.lock().await;
    deny(check_access(&st, &peer, &headers, &s)).unwrap_or_else(|| StatusCode::NO_CONTENT.into_response())
}

/// CSV export of every logged day (desktop only): open in Excel.
async fn export_csv(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> Response {
    if !local_trusted(&peer, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let s = st.store.lock().await;
    let r = wage_core::compute(&s.settings, &s.shifts, chrono::Local::now().naive_local());
    let mut out = String::from(
        "date,hours,regular_h,overtime_h,double_time_h,wages,premiums,tips,gross,federal,social_security,medicare,california,ca_sdi,total_taxes,net_check,take_home,sick_h_accrued,flags\n",
    );
    for d in r.days.iter().rev() {
        let m = &d.money;
        let w = &m.withholding;
        out += &format!(
            "{},{},{},{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{},\"{}\"\n",
            d.date,
            m.hours,
            m.regular_hours,
            m.overtime_hours,
            m.double_time_hours,
            m.wages,
            m.premiums,
            m.tips,
            m.gross,
            w.federal,
            w.social_security,
            w.medicare,
            w.california,
            w.ca_sdi,
            m.taxes,
            m.net_check,
            m.take_home,
            m.sick_hours_accrued,
            d.flags.join(" | ").replace('"', "'")
        );
    }
    ([(header::CONTENT_TYPE, "text/csv"), (header::CONTENT_DISPOSITION, "attachment; filename=\"revenue-estimator.csv\"")], out).into_response()
}

// ------------------------------------------------------------------ slip photos
// Saved as photos/<date>_<kind>_<id>.jpg so they're easy to browse by date in Explorer.

fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Files are named <date>_<kind>_<id>.<ext>; find one by id in any of the folders.
fn find_photo(dirs: &[&PathBuf], id: &str) -> Option<PathBuf> {
    let suffix = format!("_{id}");
    dirs.iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|rd| rd.flatten())
        .map(|e| e.path())
        .find(|p| p.extension().map(|x| x != "part").unwrap_or(false) && p.file_stem().and_then(|n| n.to_str()).map(|n| n.ends_with(&suffix)).unwrap_or(false))
}

fn photo_ids(dirs: &[&PathBuf]) -> Vec<String> {
    dirs.iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|rd| rd.flatten())
        .filter(|e| e.path().extension().map(|x| x != "part").unwrap_or(false))
        .filter_map(|e| e.path().file_stem().and_then(|n| n.to_str()).and_then(|b| b.rsplit('_').next()).map(String::from))
        .collect()
}

/// Recognize the uploaded file from its first bytes.
fn sniff(body: &[u8]) -> Option<&'static str> {
    if body.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if body.starts_with(b"%PDF") {
        Some("pdf")
    } else if body.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("png")
    } else if body.len() > 12 && &body[4..8] == b"ftyp" && (&body[8..12] == b"heic" || &body[8..12] == b"heix" || &body[8..12] == b"mif1") {
        Some("heic")
    } else if body.starts_with(b"PK\x03\x04") {
        Some("zip")
    } else {
        None
    }
}

#[derive(Deserialize)]
struct PhotoMeta {
    date: String,
    kind: String,
    /// For paystubs that aren't a recognized type: the file's extension (letters/digits only).
    #[serde(default)]
    ext: String,
}

async fn photo_list(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> Response {
    let s = st.store.lock().await;
    if let Some(r) = deny(check_access(&st, &peer, &headers, &s)) {
        return r;
    }
    Json(photo_ids(&[&st.photos_dir, &st.paystubs_dir])).into_response()
}

async fn photo_put(
    State(st): State<Shared>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(meta): Query<PhotoMeta>,
    body: axum::body::Bytes,
) -> Response {
    {
        let s = st.store.lock().await;
        if let Some(r) = deny(check_access(&st, &peer, &headers, &s)) {
            return r;
        }
    }
    let date_ok = meta.date.len() == 10 && meta.date.chars().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
    let is_stub = meta.kind == "paystub";
    let kind_ok = matches!(meta.kind.as_str(), "checkout" | "clockout" | "paystub");
    let ext = match (is_stub, sniff(&body)) {
        (false, Some("jpg")) => Some("jpg".to_string()),
        (false, _) => None, // slip photos are always JPEG (the app converts them)
        (true, Some(e)) => Some(e.to_string()),
        (true, None) => {
            let e = meta.ext.to_ascii_lowercase();
            let safe = !e.is_empty()
                && e.len() <= 5
                && e.chars().all(|c| c.is_ascii_alphanumeric())
                && !matches!(e.as_str(), "exe" | "bat" | "cmd" | "com" | "js" | "vbs" | "ps1" | "msi" | "scr" | "html" | "htm" | "lnk");
            Some(if safe { e } else { "bin".into() })
        }
    };
    let (Some(ext), true, true, true) = (ext, safe_id(&id), date_ok, kind_ok) else {
        return (StatusCode::BAD_REQUEST, "bad file").into_response();
    };
    if body.is_empty() {
        return (StatusCode::BAD_REQUEST, "empty file").into_response();
    }
    if find_photo(&[&st.photos_dir, &st.paystubs_dir], &id).is_none() {
        let dir = if is_stub { &st.paystubs_dir } else { &st.photos_dir };
        let path = dir.join(format!("{}_{}_{}.{}", meta.date, meta.kind, id, ext));
        let tmp = path.with_extension("part");
        if std::fs::write(&tmp, &body).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        if !peer.local() {
            let what = match meta.kind.as_str() {
                "checkout" => "checkout slip photo",
                "clockout" => "clock-out slip photo",
                _ => "paystub",
            };
            println!("  received {what} for {} ({} KB)", meta.date, body.len() / 1024);
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn photo_get(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    {
        let s = st.store.lock().await;
        if let Some(r) = deny(check_access(&st, &peer, &headers, &s)) {
            return r;
        }
    }
    if !safe_id(&id) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match find_photo(&[&st.photos_dir, &st.paystubs_dir], &id).and_then(|p| std::fs::read(&p).ok().map(|b| (p, b))) {
        Some((p, bytes)) => {
            let mime = mime_guess::from_path(&p).first_or_octet_stream().to_string();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
            Response::builder()
                .header(header::CONTENT_TYPE, mime)
                .header(header::CACHE_CONTROL, "private, max-age=31536000")
                // never render uploaded files as pages on this origin
                .header("x-content-type-options", "nosniff")
                .header(header::CONTENT_DISPOSITION, format!("inline; filename=\"{name}\""))
                .header("content-security-policy", "sandbox")
                .body(Body::from(bytes))
                .unwrap()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Desktop only: open the photos folder in File Explorer.
#[derive(Deserialize)]
struct Which {
    #[serde(default)]
    which: String,
}

async fn open_photos_folder(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap, Query(w): Query<Which>) -> StatusCode {
    if !local_trusted(&peer, &headers) {
        return StatusCode::FORBIDDEN;
    }
    open::that(if w.which == "paystubs" { &st.paystubs_dir } else { &st.photos_dir }).ok();
    StatusCode::NO_CONTENT
}

async fn ca_cert(State(st): State<Shared>) -> Response {
    (
        [(header::CONTENT_TYPE, "application/x-x509-ca-cert"), (header::CONTENT_DISPOSITION, "attachment; filename=\"RevenueEstimatorHome.crt\"")],
        st.ca_der.clone(),
    )
        .into_response()
}

fn qr_svg(data: &str) -> String {
    qrcode::QrCode::new(data.as_bytes()).map(|c| c.render::<qrcode::render::svg::Color>().min_dimensions(220, 220).quiet_zone(true).build()).unwrap_or_default()
}

/// Pairing page, shown only on this PC (it contains the pairing code).
async fn setup_page(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> Response {
    if !peer.local() || !local_host_header(&headers) {
        return Redirect::to("/phone-setup").into_response();
    }
    let s = st.store.lock().await;
    let (cert_url, app_url, ip_url) = phone_urls(&st);
    let all_ips = st.lan_ips.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    let html = include_str!("setup.html")
        .replace("{{CERT_QR}}", &qr_svg(&cert_url))
        .replace("{{CERT_URL}}", &cert_url)
        .replace("{{APP_QR}}", &qr_svg(&app_url))
        .replace("{{APP_URL}}", &app_url)
        .replace("{{IP_URL}}", &ip_url)
        .replace("{{IPS}}", &all_ips)
        .replace("{{CODE}}", &s.pairing_code)
        .replace("{{FINGERPRINT}}", &st.ca_fingerprint)
        .replace("{{VERSION}}", VERSION);
    Html(html).into_response()
}

async fn new_pairing_code(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> Response {
    if !local_trusted(&peer, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut s = st.store.lock().await;
    let old = std::mem::replace(&mut s.pairing_code, new_code());
    if let Err(e) = save_store(&st.path, &s) {
        s.pairing_code = old;
        eprintln!("! could not save the new pairing code: {e}");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    Redirect::to("/setup").into_response()
}

/// (phone setup page, app by name, app by IP address) as the phone reaches them.
fn phone_urls(st: &AppState) -> (String, String, String) {
    let ip = st.lan_ips.iter().find(|i| permitted_ip(i)).or(st.lan_ips.first()).map(|i| i.to_string()).unwrap_or_else(|| "YOUR-PC-IP".into());
    (format!("http://{ip}:{HTTP_PORT}/phone-setup"), format!("https://{MDNS_HOST}:{HTTPS_PORT}/"), format!("https://{ip}:{HTTPS_PORT}/"))
}

fn fill_phone(st: &AppState, text: &str) -> String {
    let (_, app_url, ip_url) = phone_urls(st);
    text.replace("{{FINGERPRINT}}", &st.ca_fingerprint).replace("{{APP_URL}}", &app_url).replace("{{IP_URL}}", &ip_url)
}

async fn phone_setup(State(st): State<Shared>) -> Response {
    let (_, app_url, ip_url) = phone_urls(&st);
    // The page checks that the phone trusts the certificate by reaching the app over HTTPS.
    let csp = format!(
        "default-src 'self'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self' {} {}; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
        app_url.trim_end_matches('/'),
        ip_url.trim_end_matches('/')
    );
    let csp = header::HeaderValue::from_str(&csp).unwrap_or(header::HeaderValue::from_static("default-src 'self'"));
    ([(header::CONTENT_SECURITY_POLICY, csp)], Html(fill_phone(&st, include_str!("phone_setup.html")))).into_response()
}

async fn phone_setup_js(State(st): State<Shared>) -> Response {
    ([(header::CONTENT_TYPE, "text/javascript"), (header::CACHE_CONTROL, "no-store")], fill_phone(&st, include_str!("phone_setup.js"))).into_response()
}

/// Android installs CA certificates from Settings, not from the browser: serve it as a plain file.
async fn ca_cert_android(State(st): State<Shared>) -> Response {
    (
        [(header::CONTENT_TYPE, "application/octet-stream"), (header::CONTENT_DISPOSITION, "attachment; filename=\"RevenueEstimatorHome.crt\"")],
        st.ca_der.clone(),
    )
        .into_response()
}

/// Security headers for every response.
async fn security_headers(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    // COOP only applies to trustworthy origins (HTTPS or localhost); browsers warn otherwise
    let trustworthy = req.extensions().get::<Peer>().is_some_and(|p| p.tls || p.local());
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        if !h.contains_key(k) {
            h.insert(k, header::HeaderValue::from_static(v));
        }
    };
    // The app needs WebAssembly ('wasm-unsafe-eval') but never eval(): this also
    // neutralizes pdf.js font-eval exploits (CVE-2024-4367).
    set(h, "content-security-policy", "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; connect-src 'self'; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'");
    set(h, "x-content-type-options", "nosniff");
    set(h, "referrer-policy", "no-referrer");
    set(h, "x-frame-options", "DENY");
    if trustworthy {
        set(h, "cross-origin-opener-policy", "same-origin");
    }
    set(h, "permissions-policy", "geolocation=(), microphone=(), payment=(), usb=()");
    res
}

async fn static_file(Extension(peer): Extension<Peer>, uri: Uri) -> Response {
    // Over plain HTTP, other devices only get the setup pages (they need HTTPS for the app)
    if !peer.tls && !peer.local() {
        return Redirect::to("/phone-setup").into_response();
    }
    let mut path = uri.path().trim_start_matches('/').to_string();
    if path.is_empty() {
        path = "index.html".into();
    }
    match Web::get(&path) {
        Some(f) => {
            let mime = mime_guess::from_path(&path).first_or_octet_stream();
            Response::builder()
                .header(header::CONTENT_TYPE, mime.as_ref())
                .header(header::CACHE_CONTROL, "no-cache")
                .body(Body::from(f.data.into_owned()))
                .unwrap()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn file_by_name(ext: Extension<Peer>, Path(_p): Path<String>, uri: Uri) -> Response {
    static_file(ext, uri).await
}

// ------------------------------------------------------------------ server plumbing

async fn serve(listener: TcpListener, app: Router, tls: Option<tokio_rustls::TlsAcceptor>) {
    loop {
        let Ok((stream, addr)) = listener.accept().await else { continue };
        let app = app.clone().layer(Extension(Peer { ip: canonical(addr), tls: tls.is_some() }));
        let tls = tls.clone();
        tokio::spawn(async move {
            let svc = TowerToHyperService::new(app);
            let builder = ConnBuilder::new(hyper_util::rt::TokioExecutor::new());
            match tls {
                Some(acc) => {
                    if let Ok(s) = acc.accept(stream).await {
                        builder.serve_connection(TokioIo::new(s), svc).await.ok();
                    }
                }
                None => {
                    builder.serve_connection(TokioIo::new(stream), svc).await.ok();
                }
            }
        });
    }
}

fn canonical(a: SocketAddr) -> IpAddr {
    match a.ip() {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        ip => ip,
    }
}

fn lan_ips() -> Vec<IpAddr> {
    let mut v: Vec<IpAddr> = local_ip_address::list_afinet_netifas()
        .unwrap_or_default()
        .into_iter()
        .map(|(_, ip)| ip)
        .filter(|ip| matches!(ip, IpAddr::V4(v4) if v4.is_private() && !v4.is_loopback()))
        .collect();
    // Prefer the address used for the default route
    if let Ok(primary) = local_ip_address::local_ip() {
        v.retain(|i| *i != primary);
        v.insert(0, primary);
    }
    v.dedup();
    v
}

fn start_mdns(ips: &[IpAddr]) -> Option<mdns_sd::ServiceDaemon> {
    let d = mdns_sd::ServiceDaemon::new().ok()?;
    let info = mdns_sd::ServiceInfo::new("_https._tcp.local.", "Revenue Estimator", &format!("{MDNS_HOST}."), ips, HTTPS_PORT, None).ok()?;
    d.register(info).ok()?;
    Some(d)
}

#[tokio::main]
async fn main() {
    let dir = data_dir();
    let path = dir.join("store.json");
    let store = load_store(&path);
    if let Err(e) = save_store(&path, &store) {
        eprintln!("! can't write {}: {e}", path.display());
    }

    let ips = lan_ips();
    let (ca, ca_key) = load_or_create_ca(&dir);
    let (cert_der, key_der) = server_cert(&ca, &ca_key, &ips);
    #[allow(deprecated)] // ring provider: avoids needing CMake/NASM to build on Windows
    let tls_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.into(), ca.der().clone()], rustls::pki_types::PrivateKeyDer::Pkcs8(key_der.into()))
        .expect("tls config");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls_cfg));

    let photos_dir = dir.join("photos");
    std::fs::create_dir_all(&photos_dir).ok();
    let paystubs_dir = dir.join("paystubs");
    std::fs::create_dir_all(&paystubs_dir).ok();
    let state: Shared = Arc::new(AppState {
        store: Mutex::new(store),
        path: path.clone(),
        photos_dir: photos_dir.clone(),
        paystubs_dir: paystubs_dir.clone(),
        ca_der: ca.der().to_vec(),
        ca_fingerprint: fingerprint(ca.der()),
        lan_ips: ips.clone(),
        fails: std::sync::Mutex::new(HashMap::new()),
    });

    let app = Router::new()
        .route("/api/sync", post(api_sync).layer(DefaultBodyLimit::max(SYNC_LIMIT)))
        .route("/api/check", get(api_check))
        .route("/api/photos", get(photo_list))
        .route("/api/photos/{id}", get(photo_get).put(photo_put).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/api/open-photos", post(open_photos_folder))
        .route("/export.csv", get(export_csv))
        .route("/ca.crt", get(ca_cert))
        .route("/setup", get(setup_page))
        .route("/setup/new-code", post(new_pairing_code))
        .route("/phone-setup", get(phone_setup))
        .route("/phone-setup.js", get(phone_setup_js))
        .route("/ca-android.crt", get(ca_cert_android))
        .route("/pkg/{f}", get(file_by_name))
        .fallback(static_file)
        .layer(axum::middleware::from_fn(security_headers))
        .with_state(state.clone());

    let http = TcpListener::bind(("0.0.0.0", HTTP_PORT)).await;
    let https = TcpListener::bind(("0.0.0.0", HTTPS_PORT)).await;
    let (http, https) = match (http, https) {
        (Ok(a), Ok(b)) => (a, b),
        (a, b) => {
            eprintln!("Could not open ports {HTTP_PORT}/{HTTPS_PORT}. Is Revenue Estimator already running?");
            if let Err(e) = a {
                eprintln!("  {HTTP_PORT}: {e}");
            }
            if let Err(e) = b {
                eprintln!("  {HTTPS_PORT}: {e}");
            }
            std::thread::sleep(std::time::Duration::from_secs(8));
            std::process::exit(1);
        }
    };
    let _mdns = start_mdns(&ips);

    println!("Revenue Estimator {VERSION}: desktop hub");
    println!("  Data:       {}", path.display());
    println!("  Desktop:    http://localhost:{HTTP_PORT}/");
    println!("  Phone:      https://{MDNS_HOST}:{HTTPS_PORT}/  (or https://<this PC's IP>:{HTTPS_PORT}/)");
    for ip in ips.iter().filter(|i| permitted_ip(i)) {
        println!("              https://{ip}:{HTTPS_PORT}/  (fallback)");
    }
    println!("  Pair phone: http://localhost:{HTTP_PORT}/setup");
    println!("  Slip photos: {}", photos_dir.display());
    println!("  Paystubs:   {}", paystubs_dir.display());
    println!("  Backups:    {}", dir.join("backups").display());
    println!("  Certificate SHA-256: {}", state.ca_fingerprint);
    println!("Leave this window open while you want the phone to sync. Ctrl+C to quit.");

    if std::env::var("REVEST_NO_BROWSER").is_err() {
        open::that(format!("http://localhost:{HTTP_PORT}/")).ok();
    }

    tokio::select! {
        _ = serve(http, app.clone(), None) => {},
        _ = serve(https, app, Some(acceptor)) => {},
        _ = tokio::signal::ctrl_c() => { println!("bye"); },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, v.parse().unwrap());
        }
        m
    }

    #[test]
    fn dns_rebinding_and_csrf_are_blocked() {
        let local = Peer { ip: IpAddr::V4(Ipv4Addr::LOCALHOST), tls: false };
        // the app itself
        assert!(local_trusted(&local, &h(&[("host", "localhost:8080")])));
        assert!(local_trusted(&local, &h(&[("host", "localhost:8080"), ("origin", "http://localhost:8080"), ("sec-fetch-site", "same-origin")])));
        assert!(local_trusted(&local, &h(&[("host", "127.0.0.1:8080"), ("sec-fetch-site", "none")])));
        // DNS rebinding: a website's own name pointed at 127.0.0.1
        assert!(!local_trusted(&local, &h(&[("host", "evil.example:8080")])));
        // CSRF: another site in the browser posting to localhost
        assert!(!local_trusted(&local, &h(&[("host", "localhost:8080"), ("origin", "https://evil.example")])));
        assert!(!local_trusted(&local, &h(&[("host", "localhost:8080"), ("sec-fetch-site", "cross-site")])));
        assert!(!local_trusted(&local, &h(&[("host", "localhost:8080"), ("origin", "http://localhost.evil.example")])));
        // other machines never get local trust
        let lan = Peer { ip: "192.168.1.20".parse().unwrap(), tls: true };
        assert!(!local_trusted(&lan, &h(&[("host", "localhost:8080")])));
    }

    #[test]
    fn pairing_code_compare() {
        assert!(code_matches(" abcd2345 ", "ABCD2345"));
        assert!(!code_matches("ABCD2346", "ABCD2345"));
        assert!(!code_matches("ABCD234", "ABCD2345"));
        assert!(!code_matches("", "ABCD2345"));
    }

    fn state() -> AppState {
        AppState {
            store: Mutex::new(Store {
                settings: Settings::default(),
                settings_updated_at: 0,
                shifts: vec![],
                pairing_code: "ABCD2345".into(),
                paystubs: vec![],
            }),
            path: PathBuf::from("unused"),
            photos_dir: PathBuf::new(),
            paystubs_dir: PathBuf::new(),
            ca_der: vec![],
            ca_fingerprint: String::new(),
            lan_ips: vec![],
            fails: std::sync::Mutex::new(HashMap::new()),
        }
    }

    #[test]
    fn wrong_codes_lock_out_an_address() {
        let st = state();
        let store = Store { settings: Settings::default(), settings_updated_at: 0, shifts: vec![], pairing_code: "ABCD2345".into(), paystubs: vec![] };
        let phone = Peer { ip: "192.168.1.20".parse().unwrap(), tls: true };
        let bad = h(&[("host", "revenue-estimator.local:8443"), ("x-pair-code", "WRONG123")]);
        let good = h(&[("host", "revenue-estimator.local:8443"), ("x-pair-code", "abcd2345")]);
        assert!(matches!(check_access(&st, &phone, &good, &store), Access::Ok));
        for _ in 0..MAX_FAILS {
            assert!(matches!(check_access(&st, &phone, &bad, &store), Access::Denied));
        }
        // now even the right code waits out the cool-down
        assert!(matches!(check_access(&st, &phone, &good, &store), Access::Locked));
        // another address isn't affected
        let other = Peer { ip: "192.168.1.21".parse().unwrap(), tls: true };
        assert!(matches!(check_access(&st, &other, &good, &store), Access::Ok));
        // plain HTTP from the LAN never authorizes, even with the code
        let http = Peer { ip: "192.168.1.22".parse().unwrap(), tls: false };
        assert!(matches!(check_access(&st, &http, &good, &store), Access::Denied));
    }

    #[test]
    fn ids_and_uploads() {
        assert!(safe_id("3f2a-11ee-b"));
        assert!(!safe_id("../store"));
        assert!(!safe_id("a/b"));
        assert!(!safe_id(""));
        assert_eq!(sniff(b"%PDF-1.7"), Some("pdf"));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(sniff(b"MZ\x90\x00"), None);
    }

    #[test]
    fn certificate_names_stay_inside_constraints() {
        for ip in ["192.168.1.5", "10.0.0.2", "172.20.1.1", "100.100.1.1", "169.254.3.4", "127.0.0.1"] {
            assert!(permitted_ip(&ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "192.0.2.2", "172.32.0.1", "100.128.0.1"] {
            assert!(!permitted_ip(&ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn store_saves_atomically_with_daily_backup() {
        let dir = std::env::temp_dir().join(format!("revest-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.json");
        let st = Store { settings: Settings::default(), settings_updated_at: 5, shifts: vec![], pairing_code: "ABCD2345".into(), paystubs: vec![] };
        save_store(&path, &st).unwrap();
        let back = load_store(&PathBuf::from(&path));
        assert_eq!(back.settings_updated_at, 5);
        assert!(!path.with_extension("tmp").exists());
        assert_eq!(std::fs::read_dir(dir.join("backups")).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }
}
