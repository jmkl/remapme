enum UserAction {
    Batchplay(String),
    PornDownload,
}

impl remapme::UserActions for UserAction {
    fn namespaces() -> &'static [&'static str] {
        &["batchplay", "porndownload"]
    }

    fn parse(namespace: &str, payload: &str) -> Option<Self> {
        Some(match namespace {
            "batchplay" => UserAction::Batchplay(payload.to_string()),
            "porndownload" => UserAction::PornDownload,
            _ => return None,
        })
    }
}
fn main() {
    remapme::builder()
        .on_actions(|action| match action {
            UserAction::Batchplay(payload) => {
                println!("batchplay: {payload}");
            }
            UserAction::PornDownload => {
                println!("downloading...");
            }
        })
        .spawn();
}
