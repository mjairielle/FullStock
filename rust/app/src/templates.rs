use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use minijinja::value::{Kwargs, Object, Value};
use minijinja::{Environment, context};
use sha2::{Digest, Sha256};

use crate::auth::SessionData;
use crate::db::StoreRow;

pub struct StaticAssets {
    pub static_dir: PathBuf,
    hash_cache: std::sync::RwLock<HashMap<String, (u128, String)>>,
}

impl StaticAssets {
    pub fn new(static_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            static_dir,
            hash_cache: std::sync::RwLock::new(HashMap::new()),
        })
    }

    pub fn url(&self, filename: &str) -> String {
        let rel = filename.trim_start_matches('/');
        let path = self.static_dir.join(rel);
        let mtime_ns = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        if mtime_ns > 0
            && let Ok(guard) = self.hash_cache.read()
            && let Some((cached_mtime, digest)) = guard.get(rel)
            && *cached_mtime == mtime_ns
        {
            return format!("/static/{rel}?v={digest}");
        }

        let digest = match std::fs::read(&path) {
            Ok(bytes) => {
                let sum = hex::encode(Sha256::digest(&bytes));
                let short = sum.get(..10).unwrap_or("1").to_string();
                if mtime_ns > 0
                    && let Ok(mut guard) = self.hash_cache.write()
                {
                    guard.insert(rel.to_string(), (mtime_ns, short.clone()));
                }
                short
            }
            Err(_) => "1".to_string(),
        };
        format!("/static/{rel}?v={digest}")
    }
}

pub struct TemplateEngine {
    env: Environment<'static>,
    pub static_dir: PathBuf,
}

#[derive(Debug, Clone)]
struct SessionView {
    user_id: Option<String>,
    user_name: Option<String>,
    store_id: Option<String>,
}

impl Object for SessionView {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "user_id" => self.user_id.as_deref().map(Value::from),
            "user_name" => self.user_name.as_deref().map(Value::from),
            "store_id" => self.store_id.as_deref().map(Value::from),
            _ => None,
        }
    }

    fn call_method(
        self: &Arc<Self>,
        _state: &minijinja::State<'_, '_>,
        method: &str,
        args: &[Value],
    ) -> Result<Value, minijinja::Error> {
        if method == "get" {
            let key = args.first().and_then(|v| v.as_str()).unwrap_or("");
            let default = args.get(1).cloned().unwrap_or(Value::UNDEFINED);
            return Ok(self.get_value(&Value::from(key)).unwrap_or(default));
        }
        Err(minijinja::Error::new(
            minijinja::ErrorKind::UnknownMethod,
            format!("session has no method {method}"),
        ))
    }
}

pub fn resolve_frontend_dir() -> PathBuf {
    if let Ok(p) = std::env::var("FRONTEND_DIR") {
        let pb = PathBuf::from(p);
        if pb.join("templates").is_dir() {
            return pb;
        }
    }
    let cwd = Path::new("frontend");
    if cwd.join("templates").is_dir() {
        return cwd.to_path_buf();
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../frontend")
}

impl TemplateEngine {
    pub fn new() -> Arc<Self> {
        let frontend_dir = resolve_frontend_dir();
        let templates_dir = frontend_dir.join("templates");
        let static_dir = frontend_dir.join("static");
        let assets = StaticAssets::new(static_dir.clone());

        let mut env = Environment::new();
        env.set_loader(minijinja::path_loader(&templates_dir));
        env.set_formatter(|out, state, value| {
            if value.is_safe() {
                return std::fmt::Write::write_str(out, &value.to_string()).map_err(|e| {
                    minijinja::Error::new(minijinja::ErrorKind::WriteFailure, e.to_string())
                });
            }
            if matches!(state.auto_escape(), minijinja::AutoEscape::Html) {
                let s = value.to_string();
                for ch in s.chars() {
                    let res = match ch {
                        '&' => out.write_str("&amp;"),
                        '<' => out.write_str("&lt;"),
                        '>' => out.write_str("&gt;"),
                        '"' => out.write_str("&#34;"),
                        '\'' => out.write_str("&#39;"),
                        _ => out.write_char(ch),
                    };
                    if let Err(e) = res {
                        return Err(minijinja::Error::new(
                            minijinja::ErrorKind::WriteFailure,
                            e.to_string(),
                        ));
                    }
                }
                return Ok(());
            }
            std::fmt::Write::write_str(out, &value.to_string()).map_err(|e| {
                minijinja::Error::new(minijinja::ErrorKind::WriteFailure, e.to_string())
            })
        });
        env.add_function("static_asset", move |filename: String, _kwargs: Kwargs| {
            Value::from_safe_string(assets.url(&filename))
        });

        Arc::new(Self { env, static_dir })
    }

    pub fn render(
        self: &Arc<Self>,
        template_name: &str,
        session: &SessionData,
        user_stores: &[StoreRow],
        extra: minijinja::Value,
    ) -> Result<String, minijinja::Error> {
        let mut env = self.env.clone();
        let csrf = session.csrf_token.clone();
        env.add_function("csrf_token", move || csrf.clone());

        let session_obj = Value::from_object(SessionView {
            user_id: session.user_id.clone(),
            user_name: session.user_name.clone(),
            store_id: session.store_id.clone(),
        });

        let base = context! {
            session => session_obj,
            user_stores => user_stores,
            current_store_id => session.store_id,
            current_user => session.user_name,
        };
        let merged = context! { ..extra, ..base };
        let tmpl = env.get_template(template_name)?;
        tmpl.render(merged)
    }
}
