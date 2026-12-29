//! `curl` for Soli: downloads URLs with OrbytOS's own HTTP(S) client and either shows
//! the response or saves it in Soli's Linux tree (`-o`/`-O`, relative to `/root`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use orbyt_kernel::{fs, net, persist};

const HELP: &str = "Uso: curl [opciones] <url>
  -o <archivo>   guarda la respuesta en ese archivo (dentro de Soli; relativo a /root)
  -O             guarda con el nombre del final de la URL
  -I, --head     muestra solo las cabeceras
  -i             muestra cabeceras y cuerpo
  -X <método>    GET, POST, PUT, DELETE…
  -d <datos>     envía datos (POST)
  -H <cabecera>  cabecera extra, p. ej. -H 'Accept: application/json'
  -s, -L, -f     aceptadas (las redirecciones se siguen siempre)";

/// Runs `curl` with the words after `curl`. Returns the text to show.
pub fn curl(args: &[String]) -> Result<String, String> {
    let mut url: Option<String> = None;
    let mut out: Option<String> = None;
    let mut remote_name = false;
    let mut head = false;
    let mut include = false;
    let mut method = String::from("GET");
    let mut data: Option<String> = None;
    let mut headers = String::new();
    let mut i = 0;
    let next = |i: &mut usize| -> Result<String, String> {
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| format!("curl: falta el valor de {}", args[*i - 1]))
    };
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(String::from(HELP)),
            "-o" | "--output" => out = Some(next(&mut i)?),
            "-O" | "--remote-name" => remote_name = true,
            "-I" | "--head" => {
                head = true;
                method = String::from("HEAD");
            }
            "-i" | "--include" => include = true,
            "-X" | "--request" => method = next(&mut i)?.to_ascii_uppercase(),
            "-d" | "--data" | "--data-raw" => {
                data = Some(next(&mut i)?);
                if method == "GET" {
                    method = String::from("POST");
                }
            }
            "-H" | "--header" => {
                let h = next(&mut i)?;
                if h.contains('\r') || h.contains('\n') {
                    return Err(String::from("curl: cabecera no válida"));
                }
                headers.push_str(&h);
                headers.push_str("\r\n");
            }
            "-s" | "--silent" | "-L" | "--location" | "-f" | "--fail" | "-S" | "-k" | "--insecure" | "-sL" | "-fsSL" => {}
            _ if a.starts_with('-') => return Err(format!("curl: opción no soportada {}", a)),
            _ => url = Some(a.to_string()),
        }
        i += 1;
    }
    let Some(mut url) = url else { return Ok(String::from(HELP)) };
    if !url.contains("://") {
        url = format!("http://{}", url);
    }
    if !net::is_ready() {
        return Err(String::from("curl: sin conexión de red"));
    }
    if data.is_some() && !headers.to_ascii_lowercase().contains("content-type") {
        headers.push_str("Content-Type: application/x-www-form-urlencoded\r\n");
    }
    let resp = net::http_request(&method, &url, &headers, data.as_ref().map(|d| d.as_bytes()), 30_000, 64 * 1024 * 1024)
        .map_err(|e| format!("curl: ({}) {}", url, e))?;

    let mut head_txt = format!("HTTP {}\n", resp.status_code);
    for (k, v) in &resp.headers {
        head_txt.push_str(&format!("{}: {}\n", k, v));
    }
    if head {
        return Ok(head_txt);
    }
    if remote_name && out.is_none() {
        let name = resp.final_url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("");
        out = Some(if name.is_empty() { String::from("index.html") } else { name.to_string() });
    }
    if let Some(o) = out {
        let lp = crate::normalize("/root", &o);
        let hp = crate::host_path(&lp);
        fs::write_file(&hp, &resp.body).map_err(|e| format!("curl: no se pudo guardar {}: {}", lp, e))?;
        persist::mark_dirty();
        return Ok(format!("{} bytes guardados en {} (HTTP {})", resp.body.len(), lp, resp.status_code));
    }
    let mut txt = if include { head_txt } else { String::new() };
    const SHOW: usize = 64 * 1024;
    let body = &resp.body[..resp.body.len().min(SHOW)];
    if body.iter().take(4096).filter(|&&b| b == 0).count() > 0 {
        txt.push_str(&format!("(respuesta binaria de {} bytes: usa -o para guardarla)", resp.body.len()));
    } else {
        txt.push_str(&String::from_utf8_lossy(body));
        if resp.body.len() > SHOW {
            txt.push_str(&format!("\n… ({} bytes en total; usa -o para guardarla entera)", resp.body.len()));
        }
    }
    Ok(txt)
}

/// Splits a command line into words (quotes '…' and "…", backslash escapes).
pub fn split_words(line: &str) -> Vec<String> {
    crate::apt::split_command(line)
}
