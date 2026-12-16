//! 编译期内嵌的静态资源：启动时生成内容版本号、改写引用并预压缩 gzip。
use std::collections::HashMap;

pub const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";

pub struct Asset {
    pub path: String,
    pub mime: &'static str,
    pub body: bytes::Bytes,
    pub gzip: Option<bytes::Bytes>,
    pub version: Option<String>,
    pub cache_control: &'static str,
}

impl Asset {
    pub fn version_matches(&self, requested: Option<&str>) -> bool {
        match (&self.version, requested) {
            (Some(v), Some(r)) => v == r,
            _ => false,
        }
    }
}

pub struct Assets {
    assets: HashMap<String, Asset>,
    etag_plain: String,
    etag_gzip: String,
}

macro_rules! raw_asset {
    ($out:expr, $path:expr, $mime:expr, $file:literal) => {
        $out.push(($path.to_string(), $mime, include_bytes!(concat!("../web/", $file)).to_vec()));
    };
}

impl Assets {
    pub fn prepare() -> Self {
        let mut raw: Vec<(String, &'static str, Vec<u8>)> = Vec::new();
        raw_asset!(raw, "/", HTML, "index.html");
        raw_asset!(raw, "/index.html", HTML, "index.html");
        raw_asset!(raw, "/app.js", JS, "app.js");
        raw_asset!(raw, "/js/app-state.js", JS, "js/app-state.js");
        raw_asset!(raw, "/js/http-client.js", JS, "js/http-client.js");
        raw_asset!(raw, "/js/tab-bar.js", JS, "js/tab-bar.js");
        raw_asset!(raw, "/js/theme.js", JS, "js/theme.js");
        raw_asset!(raw, "/js/terminal-pane.js", JS, "js/terminal-pane.js");
        raw_asset!(raw, "/js/terminal-connection.js", JS, "js/terminal-connection.js");
        raw_asset!(raw, "/js/pane-layout.js", JS, "js/pane-layout.js");
        raw_asset!(raw, "/js/file-api.js", JS, "js/file-api.js");
        raw_asset!(raw, "/js/file-source.js", JS, "js/file-source.js");
        raw_asset!(raw, "/js/file-browser.js", JS, "js/file-browser.js");
        raw_asset!(raw, "/js/file-transfer.js", JS, "js/file-transfer.js");
        raw_asset!(raw, "/js/file-actions.js", JS, "js/file-actions.js");
        raw_asset!(raw, "/js/text-editor.js", JS, "js/text-editor.js");
        raw_asset!(raw, "/js/app-events.js", JS, "js/app-events.js");
        raw_asset!(raw, "/js/terminal-search.js", JS, "js/terminal-search.js");
        raw_asset!(raw, "/js/clipboard.js", JS, "js/clipboard.js");
        raw_asset!(raw, "/js/mobile-key-bar.js", JS, "js/mobile-key-bar.js");
        raw_asset!(raw, "/js/editor-line-numbers.js", JS, "js/editor-line-numbers.js");
        raw_asset!(raw, "/js/authentication.js", JS, "js/authentication.js");
        raw_asset!(raw, "/js/ssh-hosts.js", JS, "js/ssh-hosts.js");

        let mut style: Vec<u8> = Vec::new();
        for part in [
            include_bytes!("../web/css/app-shell.css").as_slice(),
            include_bytes!("../web/css/file-manager.css").as_slice(),
            include_bytes!("../web/css/remote.css").as_slice(),
            include_bytes!("../web/css/terminal-panes.css").as_slice(),
            include_bytes!("../web/css/text-editor.css").as_slice(),
            include_bytes!("../web/css/dialogs.css").as_slice(),
            include_bytes!("../web/css/mobile-key-bar.css").as_slice(),
            include_bytes!("../web/css/upload-progress.css").as_slice(),
            include_bytes!("../web/css/pane-splitters.css").as_slice(),
            include_bytes!("../web/css/mobile-layout.css").as_slice(),
        ] {
            style.extend_from_slice(part);
        }
        raw.push(("/style.css".to_string(), CSS, style));

        raw_asset!(raw, "/vendor/xterm/xterm.css", CSS, "vendor/xterm/xterm.css");
        raw_asset!(raw, "/vendor/xterm/xterm.js", JS, "vendor/xterm/xterm.js");
        raw_asset!(raw, "/vendor/xterm/addon-search.js", JS, "vendor/xterm/addon-search.js");
        raw_asset!(raw, "/vendor/xterm/addon-web-links.js", JS, "vendor/xterm/addon-web-links.js");
        raw_asset!(raw, "/vendor/fonts/JetBrainsMono-Regular.woff2", "font/woff2", "vendor/fonts/JetBrainsMono-Regular.woff2");
        raw_asset!(raw, "/vendor/fonts/JetBrainsMonoNerdFontMono.woff2", "font/woff2", "vendor/fonts/JetBrainsMonoNerdFontMono.woff2");
        raw_asset!(raw, "/vendor/fonts/JuliaMono-Regular.woff2", "font/woff2", "vendor/fonts/JuliaMono-Regular.woff2");

        let mut assets: HashMap<String, Asset> = HashMap::new();
        for (path, mime, body) in raw {
            assets.insert(path.clone(), Asset {
                path,
                mime,
                body: bytes::Bytes::from(body),
                gzip: None,
                version: None,
                cache_control: "no-cache",
            });
        }

        let is_module = |a: &Asset| a.mime == JS && (a.path == "/app.js" || a.path.starts_with("/js/"));
        let paths: Vec<String> = assets.keys().cloned().collect();

        for p in &paths {
            let a = assets.get_mut(p).unwrap();
            if a.mime != HTML && a.mime != CSS && !is_module(a) {
                a.version = Some(crate::util::content_version(&a.body));
            }
        }

        // All ES modules share one content version so circular relative imports stay consistent.
        let mut module_bytes: Vec<u8> = Vec::new();
        let mut module_paths: Vec<String> = paths.iter().filter(|p| {
            let a = &assets[*p];
            is_module(a)
        }).cloned().collect();
        module_paths.sort();
        for p in &module_paths {
            let a = &assets[p];
            module_bytes.extend_from_slice(a.path.as_bytes());
            module_bytes.extend_from_slice(&a.body);
        }
        let module_version = crate::util::content_version(&module_bytes);

        let js_modules: Vec<(String, String)> = paths.iter().filter(|p| p.starts_with("/js/")).map(|p| {
            (format!("./{}", &p["/js/".len()..]), format!("./{}?v={}", &p["/js/".len()..], module_version))
        }).collect();
        for p in &module_paths {
            let a = assets.get_mut(p).unwrap();
            a.version = Some(module_version.clone());
            let from_root = a.path == "/app.js";
            let mut body = String::from_utf8_lossy(&a.body).into_owned();
            for (rel, repl) in &js_modules {
                let rel_path = if from_root {
                    format!("\"./js/{}", rel.trim_start_matches("./"))
                } else {
                    format!("\"{rel}")
                };
                // needle includes closing quote; rel_path already ends with .js
                let needle = format!("{rel_path}\"");
                let replacement = if from_root {
                    format!("\"./js/{}?v={}\"", rel.trim_start_matches("./"), module_version)
                } else {
                    format!("\"{repl}\"")
                };
                if body.contains(&needle) {
                    body = body.replace(&needle, &replacement);
                }
            }
            a.body = bytes::Bytes::from(body.into_bytes());
        }

        // Rewrite references inside CSS to versioned assets, then compute CSS versions.
        let css_paths: Vec<String> = paths.iter().filter(|p| assets[*p].mime == CSS).cloned().collect();
        for p in &css_paths {
            let mut body = String::from_utf8_lossy(&assets[p].body).into_owned();
            for other in &paths {
                let Some(v) = assets[other].version.clone() else { continue };
                if other == p {
                    continue;
                }
                let needle = format!("\"{other}\"");
                if body.contains(&needle) {
                    body = body.replace(&needle, &format!("\"{other}?v={v}\""));
                }
            }
            let a = assets.get_mut(p).unwrap();
            a.body = bytes::Bytes::from(body.into_bytes());
            a.version = Some(crate::util::content_version(&a.body));
        }

        // Rewrite references inside HTML last, so CSS/JS versions are final.
        let html_paths: Vec<String> = paths.iter().filter(|p| assets[*p].mime == HTML).cloned().collect();
        for p in &html_paths {
            let mut body = String::from_utf8_lossy(&assets[p].body).into_owned();
            for other in &paths {
                let Some(v) = assets[other].version.clone() else { continue };
                let needle = format!("\"{other}\"");
                if body.contains(&needle) {
                    body = body.replace(&needle, &format!("\"{other}?v={v}\""));
                }
            }
            assets.get_mut(p).unwrap().body = bytes::Bytes::from(body.into_bytes());
        }

        // Precompress large assets.
        for a in assets.values_mut() {
            if a.body.len() < 1024 {
                continue;
            }
            if let Ok(z) = crate::util::gzip_compress(&a.body) {
                if z.len() < a.body.len() {
                    a.gzip = Some(bytes::Bytes::from(z));
                }
            }
        }

        let raw_etag: [u8; 16] = crate::util::random_bytes();
        let hex = crate::util::hex_lower(&raw_etag);
        Self {
            assets,
            etag_plain: format!("\"{hex}\""),
            etag_gzip: format!("\"{hex}-gz\""),
        }
    }

    pub fn get(&self, path: &str) -> Option<&Asset> {
        self.assets.get(path)
    }

    pub fn etag(&self, gzip: bool) -> &str {
        if gzip { &self.etag_gzip } else { &self.etag_plain }
    }
}
