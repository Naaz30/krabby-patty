use std::fs;
use std::io::Write as StdWrite;
use std::sync::atomic::{AtomicBool, Ordering};

use esp_idf_svc::{
    eventloop::EspSystemEventLoop,
    hal::modem::WifiModemPeripheral,
    http::{
        server::{Configuration as HttpConfig, EspHttpServer},
        Method,
    },
    io::{Read, Write},
    nvs::EspDefaultNvsPartition,
    sys,
    wifi::{AccessPointConfiguration, AuthMethod, BlockingWifi, Configuration, EspWifi},
};

use crate::utils::gfx::Framebuffer;
use crate::utils::reader_font;

type AnyError = Box<dyn std::error::Error>;

const MAX_UPLOAD_BYTES: u64 = 200 * 1024 * 1024;
static UPLOADING: AtomicBool = AtomicBool::new(false); // only one upload at a time

const PAGE: &str = r#"<!doctype html>
<html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Send a book</title>
<style>
body{font-family:sans-serif;max-width:30em;margin:2em auto;padding:0 1em}
button,input{font-size:1.1em;margin:.4em 0}
progress{width:100%;height:1.4em}
</style></head><body>
<h2>Send a book to your reader</h2>
<p>Choose .epub or .txt files:</p>
<input type="file" id="f" accept=".epub,.txt" multiple><br>
<button onclick="go()">Upload</button>
<progress id="p" value="0" max="100"></progress>
<pre id="s"></pre>
<script>
function send(file){
  return new Promise(function(done){
    var x=new XMLHttpRequest();
    x.open('POST','/upload');
    x.setRequestHeader('X-Filename',encodeURIComponent(file.name));
    x.upload.onprogress=function(e){ if(e.lengthComputable) p.value=100*e.loaded/e.total; };
    x.onload=function(){ s.textContent+=file.name+': '+x.responseText+'\n'; done(); };
    x.onerror=function(){ s.textContent+=file.name+': connection lost\n'; done(); };
    x.send(file);
  });
}
async function go(){
  var files=document.getElementById('f').files;
  if(!files.length){ s.textContent='Pick a file first.'; return; }
  s.textContent='';
  for(var i=0;i<files.length;i++){ p.value=0; await send(files[i]); }
  p.value=100;
}
</script></body></html>"#;

/// The running upload server. Dropping it turns the network and the server off.
pub struct UploadServer<'a> {
    // Field order matters: the server is stopped before the network.
    _server: EspHttpServer<'static>,
    _wifi: BlockingWifi<EspWifi<'a>>,
    pub ssid: String,
    pub password: String,
    pub ip: String,
}

impl<'a> UploadServer<'a> {
    /// Starts the network (new random name and password) and the web server.
    /// `books_dir` is where uploaded books are saved
    pub fn start<M: WifiModemPeripheral + 'a>(
        modem: M,
        books_dir: &'static str,
    ) -> Result<UploadServer<'a>, AnyError> {
        let ssid = format!("krabby-{:04}", random_below(10_000));
        let password = random_password();

        let sysloop = EspSystemEventLoop::take()?;
        let nvs = EspDefaultNvsPartition::take()?;
        let mut wifi = BlockingWifi::wrap(EspWifi::new(modem, sysloop.clone(), Some(nvs))?, sysloop)?;
        wifi.set_configuration(&Configuration::AccessPoint(AccessPointConfiguration {
            ssid: ssid.as_str().try_into().map_err(|_| "network name too long")?,
            password: password.as_str().try_into().map_err(|_| "password too long")?,
            auth_method: AuthMethod::WPA2Personal,
            channel: 1,
            max_connections: 2,
            ..Default::default()
        }))?;
        wifi.start()?;
        wifi.wait_netif_up()?;
        let ip = wifi.wifi().ap_netif().get_ip_info()?.ip.to_string();

        let mut server = EspHttpServer::new(&HttpConfig {
            stack_size: 10240,
            ..Default::default()
        })?;

        server.fn_handler::<AnyError, _>("/", Method::Get, |req| {
            req.into_ok_response()?.write_all(PAGE.as_bytes())?;
            Ok(())
        })?;

        server.fn_handler::<AnyError, _>("/upload", Method::Post, move |mut req| {
            let raw_name = req.header("X-Filename").unwrap_or("").to_string();
            let length: u64 = req
                .header("Content-Length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);

            let Some(name) = clean_name(&raw_name) else {
                req.into_status_response(400)?
                    .write_all(b"Bad file name (only .epub and .txt are accepted)")?;
                return Ok(());
            };
            if length > MAX_UPLOAD_BYTES {
                req.into_status_response(413)?.write_all(b"File is too big")?;
                return Ok(());
            }
            if UPLOADING.swap(true, Ordering::SeqCst) {
                req.into_status_response(409)?
                    .write_all(b"Another upload is running, try again in a moment")?;
                return Ok(());
            }

            let result = save_upload(&mut req, books_dir, &name, length);
            UPLOADING.store(false, Ordering::SeqCst);

            match result {
                Ok(bytes) => {
                    log::info!("Upload saved: {} ({} bytes)", name, bytes);
                    let msg = format!("saved ({} KB)", (bytes + 1023) / 1024);
                    req.into_ok_response()?.write_all(msg.as_bytes())?;
                }
                Err(e) => {
                    log::warn!("Upload of {} failed: {}", name, e);
                    let msg = format!("failed: {}", e);
                    req.into_status_response(500)?.write_all(msg.as_bytes())?;
                }
            }
            Ok(())
        })?;

        log::info!("Wi-Fi upload mode: network {} password {} at http://{}", ssid, password, ip);
        Ok(UploadServer {
            _server: server,
            _wifi: wifi,
            ssid,
            password,
            ip,
        })
    }

    /// Draws the instructions (network, password, address) into the page.
    pub fn render(&self, fb: &mut Framebuffer) {
        fb.clear_white();
        let page_w = fb.width() as i32;
        let url = format!("http://{}", self.ip);
        let lines: [&str; 12] = [
            "Send a book",
            "",
            "1. Join this Wi-Fi network:",
            &self.ssid,
            "",
            "Password:",
            &self.password,
            "",
            "2. Open this page in a browser:",
            &url,
            "",
            "Press up button to stop",
        ];
        let step = reader_font::LINE_HEIGHT + 14;
        let mut y = 220;
        for line in lines {
            if !line.is_empty() {
                let w = reader_font::text_width(line);
                reader_font::draw(fb, line, ((page_w - w) / 2).max(0), y);
            }
            y += step;
        }
    }
}

/// Writes the upload to a temporary file, then swaps it in under its real name,
/// so a dropped connection never leaves a half-written book in the library.
fn save_upload<R: Read>(req: &mut R, books_dir: &str, name: &str, expected: u64) -> Result<u64, String>
where
    R::Error: std::fmt::Debug,
{
    let tmp = format!("{}/UPLOAD.TMP", books_dir);
    let target = format!("{}/{}", books_dir, name);

    let outcome = (|| -> Result<u64, String> {
        let _ = fs::remove_file(&tmp); // the card's file system may append to an old file
        let mut file = fs::File::create(&tmp).map_err(|e| format!("cannot create file: {e}"))?;
        let mut buf = vec![0u8; 4096];
        let mut total: u64 = 0;
        loop {
            let n = req.read(&mut buf).map_err(|e| format!("connection error: {e:?}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| format!("cannot write (card full?): {e}"))?;
            total += n as u64;
            if total > MAX_UPLOAD_BYTES {
                return Err("file is too big".into());
            }
        }
        if expected > 0 && total != expected {
            return Err(format!("incomplete ({} of {} bytes)", total, expected));
        }
        let _ = file.flush();
        let _ = file.sync_all();
        Ok(total)
    })();

    match outcome {
        Ok(total) => {
            // FAT cannot rename onto an existing file, so remove the old one first.
            let _ = fs::remove_file(&target);
            fs::rename(&tmp, &target).map_err(|e| format!("cannot finish: {e}"))?;
            Ok(total)
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// A random number from 0 to `n - 1`, from the chip's random number generator.
fn random_below(n: u32) -> u32 {
    unsafe { sys::esp_random() % n }
}

/// A new random password, e.g. "k7m2xq9d" (WPA2 needs 8 to 63 characters).
fn random_password() -> String {
    // Letters and digits that are hard to mix up when read off a screen (no 0/o, 1/l/i).
    const CHARS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    (0..8)
        .map(|_| CHARS[unsafe { sys::esp_random() } as usize % CHARS.len()] as char)
        .collect()
}

/// Checks the file name sent by the browser. Returns None if it is not safe.
fn clean_name(raw: &str) -> Option<String> {
    let name = percent_decode(raw);
    let name = name.trim();
    if name.is_empty() || name.len() > 120 {
        return None;
    }
    // No folders, no tricks, nothing the SD card cannot store.
    if name.contains(['/', '\\', ':']) || name.contains("..") || name.starts_with('.') {
        return None;
    }
    if name.chars().any(|c| c.is_control() || "\"*<>?|".contains(c)) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if !(lower.ends_with(".epub") || lower.ends_with(".txt")) {
        return None;
    }
    Some(name.to_string())
}

/// "My%20Book.epub" -> "My Book.epub"
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}