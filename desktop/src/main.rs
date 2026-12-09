//! Revenue Estimator: desktop hub (Windows 11).
//!
//! * Keeps the master copy of your shifts in %APPDATA%\RevenueEstimator\store.json
//! * Serves the app to this PC at http://localhost:8080 (the "desktop app")
//! * Serves the same app to your iPhone over HTTPS on your home Wi-Fi at
//!   https://revenue-estimator.local:8443 (plus the PC's IP address as a fallback).
//!   The iPhone keeps working offline and syncs whenever it can reach this PC.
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
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};
use tokio::{net::TcpListener, sync::Mutex};
use wage_core::{merge, paystub::{merge_records, PaystubRecord}, Settings, Shift};

const HTTP_PORT: u16 = 8080;
const HTTPS_PORT: u16 = 8443;
const MDNS_HOST: &str = "revenue-estimator.local";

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
    lan_ips: Vec<IpAddr>,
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

fn save_store(path: &PathBuf, s: &Store) {
    // write-then-rename so a crash never leaves a half-written file
    let tmp = path.with_extension("tmp");
    if let Ok(json) = serde_json::to_string_pretty(s) {
        if std::fs::write(&tmp, json).is_ok() {
            std::fs::rename(&tmp, path).ok();
        }
    }
}

// ------------------------------------------------------------------ certificates

/// A private certificate authority that lives only on this PC. You install its
/// certificate on your iPhone once; the PC then issues itself an HTTPS cert.
fn load_or_create_ca(dir: &PathBuf) -> (rcgen::Certificate, rcgen::KeyPair) {
    use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, KeyUsagePurpose};
    let key_path = dir.join("ca.key.pem");
    let params_path = dir.join("ca.params.json");
    let key = std::fs::read_to_string(&key_path)
        .ok()
        .and_then(|p| KeyPair::from_pem(&p).ok())
        .unwrap_or_else(|| {
            let k = KeyPair::generate().expect("keygen");
            std::fs::write(&key_path, k.serialize_pem()).ok();
            k
        });
    // Fixed validity window, stored so the CA cert is byte-for-byte stable across restarts
    let (nb, na): (i64, i64) = std::fs::read_to_string(&params_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| {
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
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    p.not_before = time::OffsetDateTime::from_unix_timestamp(nb).unwrap();
    p.not_after = time::OffsetDateTime::from_unix_timestamp(na).unwrap();
    p.serial_number = Some(rcgen::SerialNumber::from(vec![1, 7, 2, 6]));
    let cert = p.self_signed(&key).expect("ca cert");
    (cert, key)
}

fn server_cert(ca: &rcgen::Certificate, ca_key: &rcgen::KeyPair, ips: &[IpAddr]) -> (Vec<u8>, Vec<u8>) {
    use rcgen::{CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair, SanType};
    let mut names = vec![MDNS_HOST.to_string(), "localhost".to_string()];
    if let Ok(h) = hostname::get() {
        let h = h.to_string_lossy().to_lowercase();
        names.push(format!("{h}.local"));
        names.push(h);
    }
    let mut p = CertificateParams::new(names).expect("names");
    for ip in ips.iter().copied().chain([IpAddr::V4(Ipv4Addr::LOCALHOST)]) {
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

fn authorized(peer: &Peer, headers: &HeaderMap, store: &Store) -> bool {
    (peer.local() && local_host_header(headers))
        || (peer.tls
            && headers
                .get("x-pair-code")
                .and_then(|v| v.to_str().ok())
                .map(|c| c.trim().eq_ignore_ascii_case(&store.pairing_code))
                .unwrap_or(false))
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

async fn api_sync(
    State(st): State<Shared>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
    Json(inp): Json<SyncIn>,
) -> Response {
    let mut s = st.store.lock().await;
    if !authorized(&peer, &headers, &s) {
        return (StatusCode::UNAUTHORIZED, "pairing code missing or wrong").into_response();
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
    save_store(&st.path, &s);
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

async fn api_check(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> StatusCode {
    let s = st.store.lock().await;
    if authorized(&peer, &headers, &s) { StatusCode::NO_CONTENT } else { StatusCode::UNAUTHORIZED }
}

/// CSV export of every logged day (desktop only): open in Excel.
async fn export_csv(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> Response {
    if !peer.local() || !local_host_header(&headers) {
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
            d.date, m.hours, m.regular_hours, m.overtime_hours, m.double_time_hours, m.wages, m.premiums, m.tips,
            m.gross, w.federal, w.social_security, w.medicare, w.california, w.ca_sdi, m.taxes, m.net_check,
            m.take_home, m.sick_hours_accrued, d.flags.join(" | ").replace('"', "'")
        );
    }
    (
        [
            (header::CONTENT_TYPE, "text/csv"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"revenue-estimator.csv\""),
        ],
        out,
    )
        .into_response()
}

// ------------------------------------------------------------------ slip photos
// Saved as photos/<date>_<kind>_<id>.jpg so they're easy to browse by date in Explorer.

fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Files are named <date>_<kind>_<id>.<ext>; find one by id in any of the folders.
fn find_photo(dirs: &[&PathBuf], id: &str) -> Option<PathBuf> {
    let suffix = format!("_{id}");
    dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flat_map(|rd| rd.flatten()).map(|e| e.path()).find(|p| {
        p.extension().map(|x| x != "part").unwrap_or(false)
            && p.file_stem().and_then(|n| n.to_str()).map(|n| n.ends_with(&suffix)).unwrap_or(false)
    })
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
    if body.starts_with(&[0xFF, 0xD8, 0xFF]) { Some("jpg") }
    else if body.starts_with(b"%PDF") { Some("pdf") }
    else if body.starts_with(&[0x89, b'P', b'N', b'G']) { Some("png") }
    else if body.len() > 12 && &body[4..8] == b"ftyp" && (&body[8..12] == b"heic" || &body[8..12] == b"heix" || &body[8..12] == b"mif1") { Some("heic") }
    else if body.starts_with(b"PK\x03\x04") { Some("zip") }
    else { None }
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
    if !authorized(&peer, &headers, &s) {
        return StatusCode::UNAUTHORIZED.into_response();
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
        if !authorized(&peer, &headers, &s) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    let date_ok = meta.date.len() == 10
        && meta.date.chars().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
    let is_stub = meta.kind == "paystub";
    let kind_ok = matches!(meta.kind.as_str(), "checkout" | "clockout" | "paystub");
    let ext = match (is_stub, sniff(&body)) {
        (false, Some("jpg")) => Some("jpg".to_string()),
        (false, _) => None, // slip photos are always JPEG (the app converts them)
        (true, Some(e)) => Some(e.to_string()),
        (true, None) => {
            let e = meta.ext.to_ascii_lowercase();
            let safe = !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric())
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
            let what = match meta.kind.as_str() { "checkout" => "checkout slip photo", "clockout" => "clock-out slip photo", _ => "paystub" };
            println!("  received {what} for {} ({} KB)", meta.date, body.len() / 1024);
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn photo_get(
    State(st): State<Shared>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    {
        let s = st.store.lock().await;
        if !authorized(&peer, &headers, &s) {
            return StatusCode::UNAUTHORIZED.into_response();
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
    if !peer.local() || !local_host_header(&headers) {
        return StatusCode::FORBIDDEN;
    }
    open::that(if w.which == "paystubs" { &st.paystubs_dir } else { &st.photos_dir }).ok();
    StatusCode::NO_CONTENT
}

async fn ca_cert(State(st): State<Shared>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"RevenueEstimatorHome.crt\""),
        ],
        st.ca_der.clone(),
    )
        .into_response()
}

fn qr_svg(data: &str) -> String {
    qrcode::QrCode::new(data.as_bytes())
        .map(|c| c.render::<qrcode::render::svg::Color>().min_dimensions(220, 220).quiet_zone(true).build())
        .unwrap_or_default()
}

/// Pairing page, shown only on this PC (it contains the pairing code).
async fn setup_page(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> Response {
    if !peer.local() || !local_host_header(&headers) {
        return Redirect::to("/phone-setup").into_response();
    }
    let s = st.store.lock().await;
    let ip = st.lan_ips.first().map(|i| i.to_string()).unwrap_or_else(|| "YOUR-PC-IP".into());
    let cert_url = format!("http://{ip}:{HTTP_PORT}/phone-setup");
    let app_url = format!("https://{MDNS_HOST}:{HTTPS_PORT}/");
    let ip_url = format!("https://{ip}:{HTTPS_PORT}/");
    let all_ips = st.lan_ips.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    let html = include_str!("setup.html")
        .replace("{{CERT_QR}}", &qr_svg(&cert_url))
        .replace("{{CERT_URL}}", &cert_url)
        .replace("{{APP_QR}}", &qr_svg(&app_url))
        .replace("{{APP_URL}}", &app_url)
        .replace("{{IP_URL}}", &ip_url)
        .replace("{{IPS}}", &all_ips)
        .replace("{{CODE}}", &s.pairing_code);
    Html(html).into_response()
}

async fn new_pairing_code(State(st): State<Shared>, Extension(peer): Extension<Peer>, headers: HeaderMap) -> Response {
    if !peer.local() || !local_host_header(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut s = st.store.lock().await;
    s.pairing_code = new_code();
    save_store(&st.path, &s);
    Redirect::to("/setup").into_response()
}

async fn phone_setup() -> Html<&'static str> {
    Html(include_str!("phone_setup.html"))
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
    let info = mdns_sd::ServiceInfo::new(
        "_https._tcp.local.",
        "Revenue Estimator",
        &format!("{MDNS_HOST}."),
        ips,
        HTTPS_PORT,
        None,
    )
    .ok()?;
    d.register(info).ok()?;
    Some(d)
}

#[tokio::main]
async fn main() {
    let dir = data_dir();
    let path = dir.join("store.json");
    let store = load_store(&path);
    save_store(&path, &store);

    let ips = lan_ips();
    let (ca, ca_key) = load_or_create_ca(&dir);
    let (cert_der, key_der) = server_cert(&ca, &ca_key, &ips);
    #[allow(deprecated)] // ring provider: avoids needing CMake/NASM to build on Windows
    let tls_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![cert_der.into(), ca.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key_der.into()),
        )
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
        lan_ips: ips.clone(),
    });

    let app = Router::new()
        .route("/api/sync", post(api_sync))
        .route("/api/check", get(api_check))
        .route("/api/photos", get(photo_list))
        .route("/api/photos/{id}", get(photo_get).put(photo_put).layer(DefaultBodyLimit::max(25 * 1024 * 1024)))
        .route("/api/open-photos", post(open_photos_folder))
        .route("/export.csv", get(export_csv))
        .route("/ca.crt", get(ca_cert))
        .route("/setup", get(setup_page))
        .route("/setup/new-code", post(new_pairing_code))
        .route("/phone-setup", get(phone_setup))
        .route("/pkg/{f}", get(file_by_name))
        .fallback(static_file)
        .with_state(state);

    let http = TcpListener::bind(("0.0.0.0", HTTP_PORT)).await;
    let https = TcpListener::bind(("0.0.0.0", HTTPS_PORT)).await;
    let (http, https) = match (http, https) {
        (Ok(a), Ok(b)) => (a, b),
        (a, b) => {
            eprintln!("Could not open ports {HTTP_PORT}/{HTTPS_PORT}. Is Revenue Estimator already running?");
            if let Err(e) = a { eprintln!("  {HTTP_PORT}: {e}"); }
            if let Err(e) = b { eprintln!("  {HTTPS_PORT}: {e}"); }
            std::thread::sleep(std::time::Duration::from_secs(8));
            std::process::exit(1);
        }
    };
    let _mdns = start_mdns(&ips);

    println!("Revenue Estimator: desktop hub");
    println!("  Data:       {}", path.display());
    println!("  Desktop:    http://localhost:{HTTP_PORT}/");
    println!("  iPhone:     https://{MDNS_HOST}:{HTTPS_PORT}/");
    for ip in &ips {
        println!("              https://{ip}:{HTTPS_PORT}/  (fallback)");
    }
    println!("  Pair phone: http://localhost:{HTTP_PORT}/setup");
    println!("  Slip photos: {}", photos_dir.display());
    println!("  Paystubs:   {}", paystubs_dir.display());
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
