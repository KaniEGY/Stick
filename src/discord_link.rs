//! Optional desktop identity link. Never grant room permissions based on
//! local profile data. Discord does not provide storage for Stick artwork.
use super::{browser_open, encode, parameter, random_bytes, URL_SAFE_NO_PAD};
use crate::{profile::UserProfile, tr, AppLang};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
const CALLBACK: &str = "http://127.0.0.1:53147/discord";
const CLIENT: &str = match option_env!("STICK_DISCORD_CLIENT_ID") {
    Some(v) => v,
    None => "",
};
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct Identity {
    id: String,
    username: String,
}
#[derive(Default)]
pub(crate) struct Link {
    app_id: String,
    pending: Option<mpsc::Receiver<Option<Identity>>>,
    cancel: Arc<AtomicBool>,
    failed: bool,
}
impl Drop for Link {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
fn valid(id: &str) -> bool {
    (16..=20).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_digit())
        && id.parse::<u64>().is_ok_and(|n| n > 0)
}
fn auth_url(app: &str, state: &str, verifier: &str) -> String {
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    format!("https://discord.com/oauth2/authorize?response_type=code&client_id={app}&scope=identify&redirect_uri={}&state={state}&code_challenge_method=S256&code_challenge={challenge}",encode(CALLBACK))
}
fn callback(request: &str, state: &str) -> Option<Result<String, ()>> {
    let uri = request
        .lines()
        .next()?
        .strip_prefix("GET ")?
        .split_whitespace()
        .next()?;
    let query = uri.strip_prefix("/discord?")?;
    if parameter(query, "state").as_deref() != Some(state) {
        return None;
    }
    Some(
        parameter(query, "code")
            .filter(|c| !c.is_empty() && c.len() <= 2048)
            .ok_or(()),
    )
}
fn decode_identity(user: &Value) -> Option<Identity> {
    let id = user["id"].as_str()?;
    let username = user["username"].as_str()?;
    if !valid(id)
        || username.is_empty()
        || username.len() > 128
        || username.chars().any(char::is_control)
    {
        return None;
    }
    Some(Identity {
        id: id.into(),
        username: username.into(),
    })
}
fn connect(client: &str, cancel: &AtomicBool) -> Option<Identity> {
    if !valid(client) {
        return None;
    }
    let listener = TcpListener::bind("127.0.0.1:53147").ok()?;
    listener.set_nonblocking(true).ok()?;
    let verifier = URL_SAFE_NO_PAD.encode(random_bytes::<64>().ok()?);
    let state = URL_SAFE_NO_PAD.encode(random_bytes::<24>().ok()?);
    browser_open(&auth_url(client, &state, &verifier)).ok()?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let code = loop {
        if Instant::now() >= deadline || cancel.load(Ordering::Acquire) {
            return None;
        }
        let (mut socket, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(80));
                continue;
            }
            Err(_) => return None,
        };
        socket.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .ok()?;
        let mut data = [0u8; 8192];
        let mut n = 0;
        while n < data.len() && Instant::now() < deadline && !cancel.load(Ordering::Acquire) {
            let Ok(count) = socket.read(&mut data[n..]) else {
                break;
            };
            n += count;
            if count == 0 || data[..n].contains(&b'\n') {
                break;
            }
        }
        let Some(code) = callback(&String::from_utf8_lossy(&data[..n]), &state) else {
            continue;
        };
        let _=socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nReturn to Stick to check your Discord link.");
        break code.ok()?;
    };
    drop(listener);
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let client_http = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(15))
        .build();
    let token = client_http
        .post("https://discord.com/api/v10/oauth2/token")
        .send_form(&[
            ("client_id", client),
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", CALLBACK),
            ("code_verifier", &verifier),
        ])
        .ok()?
        .into_json::<Value>()
        .ok()?;
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let bearer = token["access_token"].as_str()?;
    let user = client_http
        .get("https://discord.com/api/v10/users/@me")
        .set("Authorization", &format!("Bearer {bearer}"))
        .call()
        .ok()?
        .into_json::<Value>()
        .ok()?;
    decode_identity(&user)
}
impl Link {
    pub(crate) fn poll(&mut self, ctx: &egui::Context, profile: &mut UserProfile) {
        let Some(rx) = &self.pending else { return };
        match rx.try_recv() {
            Ok(Some(identity)) => {
                profile.discord = Some(identity);
                profile.save();
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(150));
                return;
            }
            _ => self.failed = true,
        }
        self.pending = None;
    }
    pub(crate) fn ui(&mut self, ui: &mut egui::Ui, lang: AppLang, profile: &mut UserProfile) {
        let t = |en: &str, ar: &str| tr(lang, en, ar);
        ui.heading(
            egui::RichText::new(t("Discord · optional", "ديسكورد · اختياري"))
                .color(egui::Color32::from_rgb(161, 168, 255)),
        );
        ui.label(t("Links your Discord identity to this local artist profile. Use Drive for cloud backups.","الربط بملف الفنان على الجهاز ده. النسخ السحابي متاح من جوجل درايف."));
        if let Some(id) = profile.discord.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("@{}", id.username));
                if ui
                    .button(t("Unlink on this device", "فصل الربط هنا"))
                    .clicked()
                {
                    profile.discord = None;
                    profile.save();
                }
            });
        } else if self.pending.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Continue in your browser", "كمّل في المتصفح"));
                if ui.button(t("Cancel", "إلغاء")).clicked() {
                    self.cancel.store(true, Ordering::Release);
                    self.pending = None;
                }
            });
        } else {
            if !valid(CLIENT) {
                ui.small(t(
                    "Awaiting Stick's Discord application ID.",
                    "مستنيين تسجيل تطبيق Stick عند ديسكورد.",
                ));
                ui.collapsing(t("Developer setup", "إعداد المطوّر"), |ui| {
                    ui.hyperlink_to(
                        "Discord Developer Portal",
                        "https://discord.com/developers/applications",
                    );
                    ui.label(t(
                        "Public Client · OAuth2 redirect",
                        "تطبيق عام · عنوان الرجوع",
                    ));
                    ui.monospace(CALLBACK);
                    if ui.button(t("Copy redirect", "نسخ العنوان")).clicked() {
                        ui.ctx().copy_text(CALLBACK.into());
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.app_id)
                            .char_limit(20)
                            .hint_text("Public Application ID"),
                    );
                });
            }
            let id = if valid(CLIENT) {
                CLIENT
            } else {
                self.app_id.trim()
            };
            if ui
                .add_enabled(
                    valid(id),
                    egui::Button::new(t("Link Discord", "ربط ديسكورد")),
                )
                .clicked()
            {
                let (tx, rx) = mpsc::channel();
                self.failed = false;
                self.pending = Some(rx);
                self.cancel = Arc::new(AtomicBool::new(false));
                let cancel = self.cancel.clone();
                let client = id.to_string();
                let _ = std::thread::Builder::new()
                    .name("Discord identity".into())
                    .spawn(move || {
                        let _ = tx.send(connect(&client, &cancel));
                    });
            }
            if self.failed {
                ui.colored_label(
                    crate::studio_ui::ROSE,
                    t(
                        "Link failed or cancelled. Check the application and redirect.",
                        "الربط متِمش. راجع معرّف التطبيق وعنوان الرجوع.",
                    ),
                );
            }
        }
        ui.separator();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_expected_callback_can_link() {
        assert_eq!(
            callback("GET /discord?code=hello%2B&state=abc HTTP/1.1", "abc"),
            Some(Ok("hello+".into()))
        );
        for req in [
            "GET /discord?code=bad&state=xyz",
            "GET /?state=abc&code=x",
            "POST /discord?state=abc&code=x",
        ] {
            assert!(callback(req, "abc").is_none());
        }
        let url = auth_url("12345678901234567", "abc", "verifier-not-for-url");
        assert!(
            url.contains("scope=identify&")
                && url.contains("code_challenge_method=S256")
                && !url.contains("verifier-not-for-url")
        );
        assert!(!valid("123456789012345&scope=bot"));
    }
    #[test]
    fn local_binding_keeps_progress_and_no_bearer() {
        let mut p = UserProfile {
            xp: 988,
            ..Default::default()
        };
        p.discord = decode_identity(
            &serde_json::json!({"id":"123456789012345678","username":"ink","access_token":"private"}),
        );
        assert!(p.discord.is_some());
        let saved = serde_json::to_string(&p).unwrap();
        assert!(!saved.contains("private"));
        let q: UserProfile = serde_json::from_str(&saved).unwrap();
        assert_eq!(q.discord, p.discord);
        assert_eq!(q.xp, 988);
    }
}
