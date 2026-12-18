/// What `batchplay("...")` carries from the config script, decoded into a
/// struct instead of being handled as a bare `Value`.
struct BatchplayPayload {
    text: String,
}

enum UserAction {
    Batchplay(BatchplayPayload),
    PornDownload,
}

impl remapme::UserActions for UserAction {
    fn namespaces() -> &'static [&'static str] {
        &["batchplay", "porndownload"]
    }

    fn parse(namespace: &str, payload: &remapme::Value) -> Option<Self> {
        Some(match namespace {
            "batchplay" => {
                let text = match payload {
                    remapme::Value::Str(s) => s.clone(),
                    other => other.to_string(),
                };
                UserAction::Batchplay(BatchplayPayload { text })
            }
            "porndownload" => UserAction::PornDownload,
            _ => return None,
        })
    }
}
fn main() {
    remapme::builder()
        .config_loader(load_config_document)
        .on_actions(|action| match action {
            UserAction::Batchplay(payload) => {
                println!("batchplay: {}", payload.text);
            }
            UserAction::PornDownload => {
                println!("downloading...");
            }
        })
        .spawn();
}

// ---- config loading (host-side ntek embedding) ---------------------------
// Remapme is format-agnostic; this host program owns the ntek engine that
// evaluates config.ntek (constructors for registered namespaces, `include`
// merging) and converts the result into remapme's document `Value`.

fn load_config_document(
    path: &std::path::Path,
    namespaces: &[String],
) -> Result<remapme::Value, String> {
    let doc = read_document(path, &mut Vec::new(), namespaces)?;
    Ok(convert(&doc))
}

fn read_document(
    path: &std::path::Path,
    stack: &mut Vec<std::path::PathBuf>,
    namespaces: &[String],
) -> Result<ntek::Value, String> {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if stack.contains(&key) {
        return Err(format!("{}: included twice (include loop)", path.display()));
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let engine = ntek_engine(namespaces);
    let script = engine
        .compile_at(&text, path)
        .map_err(|e| render_err(&e, &text, path))?;
    let mut doc = engine
        .call_fn(&script, "config", vec![])
        .map_err(|e| render_err(&e, &text, path))?;
    let dir = path.parent().unwrap_or(std::path::Path::new(".")).to_path_buf();
    let ntek::Value::Object(ref mut obj) = doc else {
        return Err(format!(
            "{}: config() must return an object, got {}",
            path.display(),
            doc.type_of()
        ));
    };
    let mut includes = Vec::new();
    match obj.fields.remove("include") {
        None => {}
        Some(ntek::Value::Vec(items)) => {
            for item in items {
                match item {
                    ntek::Value::Str(s) => {
                        let p = std::path::Path::new(&s);
                        includes.push(if p.is_absolute() { p.to_path_buf() } else { dir.join(p) });
                    }
                    other => {
                        return Err(format!(
                            "{}: include entries must be strings, found {other}",
                            path.display()
                        ))
                    }
                }
            }
        }
        Some(other) => {
            return Err(format!(
                "{}: `include` must be an array of file names, found {other}",
                path.display()
            ))
        }
    }
    stack.push(key);
    let mut merged = ntek::Value::json_object(Vec::<(&str, ntek::Value)>::new());
    for inc in includes {
        let inc_doc = read_document(&inc, stack, namespaces)?;
        merge_values(&mut merged, inc_doc);
    }
    stack.pop();
    merge_values(&mut merged, doc);
    Ok(merged)
}

fn merge_values(base: &mut ntek::Value, over: ntek::Value) {
    match (base, over) {
        (ntek::Value::Object(b), ntek::Value::Object(o)) => {
            for (k, v) in o.fields {
                if let Some(existing) = b.fields.get_mut(&k) {
                    merge_values(existing, v);
                } else {
                    b.fields.insert(k, v);
                }
            }
        }
        (b, o) => *b = o,
    }
}

fn convert(v: &ntek::Value) -> remapme::Value {
    match v {
        ntek::Value::Null | ntek::Value::Void => remapme::Value::Null,
        ntek::Value::Bool(b) => remapme::Value::Bool(*b),
        ntek::Value::Int(n) => remapme::Value::Int(*n),
        ntek::Value::Float(x) => remapme::Value::Float(*x),
        ntek::Value::Str(s) => remapme::Value::Str(s.clone()),
        ntek::Value::Vec(items) => {
            remapme::Value::Vec(items.iter().map(convert).collect())
        }
        ntek::Value::Object(o) => remapme::Value::Object(
            o.fields.iter().map(|(k, v)| (k.clone(), convert(v))).collect(),
        ),
        ntek::Value::Option(o) => o.as_ref().map_or(remapme::Value::Null, |b| convert(b)),
        ntek::Value::Result(r) => match r {
            Ok(v) | Err(v) => convert(v),
        },
        ntek::Value::Enum(_, variant) => remapme::Value::Str(variant.clone()),
        ntek::Value::Type(t) => remapme::Value::Str(t.to_string()),
        ntek::Value::Function(_) => remapme::Value::Str("<fn>".into()),
        ntek::Value::Host(_) | ntek::Value::Js(_) => remapme::Value::Str(v.to_string()),
        // inert `defer name(args)` capture; a dispatching host turns it
        // into an action marker before it reaches a document
        ntek::Value::Deferred { .. } => remapme::Value::Str(v.to_string()),
    }
}

fn render_err(e: &ntek::Error, text: &str, path: &std::path::Path) -> String {
    match e.span {
        Some(_) => e.render(text, &path.display().to_string()),
        None => format!("{}: {e}", path.display()),
    }
}

fn user_action_value(name: &str, payload: ntek::Value) -> ntek::Value {
    ntek::Value::json_object([
        ("__remapme_action", ntek::Value::Str(name.to_string())),
        ("payload", payload),
    ])
}

fn constructor_name(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let first_ok = lower.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let rest_ok = lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    const RESERVED: &[&str] = &[
        "print", "format", "typeof", "int", "float", "str", "serialize",
        "serialize_pretty", "json_parse", "decode", "deserialize",
        "let", "const", "fn", "return", "if", "else", "for", "in", "while",
        "json", "true", "false", "match", "enum", "import",
    ];
    (first_ok && rest_ok && !RESERVED.contains(&lower.as_str())).then_some(lower)
}

fn ntek_engine(namespaces: &[String]) -> ntek::Engine {
    let mut engine = ntek::Engine::new();
    engine.set_limits(ntek::Limits {
        max_steps: Some(2_000_000),
        max_duration: Some(std::time::Duration::from_secs(2)),
        ..ntek::Limits::default()
    });
    let mut seen = std::collections::HashSet::new();
    for name in namespaces {
        let Some(lower) = constructor_name(name) else { continue };
        if !seen.insert(lower.clone()) {
            continue;
        }
        engine.register_fn(&lower.clone(), move |payload: ntek::Value| {
            user_action_value(&lower, payload)
        });
    }
    engine
}

