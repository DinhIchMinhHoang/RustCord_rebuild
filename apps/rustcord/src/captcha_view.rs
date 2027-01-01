//! Discord sometimes answers a request with "captcha required", served by hCaptcha,
//! Cloudflare Turnstile or Google's reCAPTCHA. This shows that challenge for the person
//! to solve: the service's own widget in an embedded webview (WebView2), locked down like
//! the login page. RustCord never solves anything itself; it only carries the widget's
//! answer back to Discord with the request.
//!
//! The page is incognito and never sees the account's token: it is Discord's
//! `robots.txt` (so the widget runs on discord.com, the host the site key belongs to)
//! with its content replaced by the widget.

use eframe::egui;
use std::sync::mpsc::{sync_channel, Receiver};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::raw_window_handle::HasWindowHandle;
use wry::{WebContext, WebView, WebViewBuilder};

/// Who serves the challenge (Discord's `captcha_service`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Service {
    HCaptcha,
    Turnstile,
    /// The box to tick.
    Recaptcha,
    /// No box of its own: it looks at the page and answers, so RustCord puts a button first.
    RecaptchaEnterprise,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::HCaptcha => "hCaptcha",
            Self::Turnstile => "Cloudflare Turnstile",
            Self::Recaptcha | Self::RecaptchaEnterprise => "reCAPTCHA",
        }
    }
}

/// The key Discord's client uses for a reCAPTCHA that names none, as for the one an
/// account has to solve before it goes on ("Verification Required").
const RECAPTCHA_KEY: &str = "6Lef5iQTAAAAAKeIvIY-DeexoO3gj7ryl9rLMEnn";

/// What Discord's "captcha required" reply asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Challenge {
    pub service: Service,
    pub sitekey: String,
    pub rqdata: Option<String>,
    pub rqtoken: Option<String>,
    pub session_id: Option<String>,
    /// What it is for, as Discord calls it (reCAPTCHA Enterprise is told).
    pub flow: Option<String>,
}

impl Challenge {
    /// Read the challenge out of a failed request's error text (Discord's JSON reply
    /// follows the status). `None` unless it asks for a captcha RustCord knows.
    pub fn from_error(error: &str) -> Option<Self> {
        let json = &error[error.find('{')?..];
        let v: serde_json::Value = serde_json::from_str(json).ok()?;
        // Other errors are JSON too, and must not read as a reCAPTCHA that names nothing.
        let captcha = ["captcha_key", "captcha_sitekey", "captcha_service"].iter().any(|k| !v[*k].is_null());
        Self::read(&v).filter(|_| captcha)
    }

    /// The same, from a reply that wants a captcha.
    pub fn read(v: &serde_json::Value) -> Option<Self> {
        let text = |k: &str| v[k].as_str().filter(|text| !text.is_empty()).map(String::from);
        let sitekey = text("captcha_sitekey");
        let service = match v["captcha_service"].as_str() {
            Some("hcaptcha") => Service::HCaptcha,
            Some("turnstile") => Service::Turnstile,
            Some("recaptcha") => Service::Recaptcha,
            Some("recaptcha_enterprise") => Service::RecaptchaEnterprise,
            Some(_) => return None,
            None if sitekey.is_some() => Service::HCaptcha,
            None => Service::Recaptcha,
        };
        let recaptcha = matches!(service, Service::Recaptcha | Service::RecaptchaEnterprise);
        let sitekey = sitekey.or_else(|| recaptcha.then(|| RECAPTCHA_KEY.into()))?;
        // A site key goes into the page's script: only the characters one is made of.
        if sitekey.len() > 64 || !sitekey.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return None;
        }
        Some(Self { service, sitekey, rqdata: text("captcha_rqdata"), rqtoken: text("captcha_rqtoken"), session_id: text("captcha_session_id"), flow: text("user_flow") })
    }
}

pub struct CaptchaView {
    view: WebView,
    /// Its WebView2 folder, the login page's, kept for as long as the view.
    _context: Box<WebContext>,
    answers: Receiver<String>,
    service: Service,
}

fn https_host(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    (url.scheme() == "https").then(|| url.host_str().map(str::to_ascii_lowercase)).flatten()
}

fn allowed_navigation(value: &str) -> bool {
    match https_host(value) {
        Some(h) => h == "discord.com" || h == "hcaptcha.com" || h.ends_with(".hcaptcha.com") || h == "challenges.cloudflare.com",
        None => value == "about:blank",
    }
}

/// [`allowed_navigation`], and Google's reCAPTCHA pages for its own challenges only.
fn allowed_for(service: Service, value: &str) -> bool {
    if !matches!(service, Service::Recaptcha | Service::RecaptchaEnterprise) {
        return allowed_navigation(value);
    }
    match https_host(value) {
        Some(h) => matches!(h.as_str(), "discord.com" | "recaptcha.net" | "www.recaptcha.net" | "www.google.com" | "recaptcha.google.com"),
        None => value == "about:blank",
    }
}

fn bounds(rect: egui::Rect, pixels_per_point: f32) -> wry::Rect {
    wry::Rect {
        position: PhysicalPosition::new((rect.left() * pixels_per_point) as i32, (rect.top() * pixels_per_point) as i32).into(),
        size: PhysicalSize::new((rect.width() * pixels_per_point) as u32, (rect.height() * pixels_per_point) as u32).into(),
    }
}

/// The widget's script and the code that renders it, as Discord web does for each
/// service. hCaptcha gets the request data; Turnstile takes none, and Discord web
/// resets it after an error (3 s later, at most three times) instead of letting it
/// retry on its own.
fn widget(challenge: &Challenge, capability: &str) -> (&'static str, String) {
    match challenge.service {
        Service::HCaptcha => {
            let rqdata = serde_json::to_string(&challenge.rqdata).unwrap_or_else(|_| "null".into());
            (
                "https://js.hcaptcha.com/1/api.js?render=explicit&onload=__rustcordCaptcha",
                format!(
                    r#"var id = hcaptcha.render("c", {{
        sitekey: "{sitekey}",
        theme: "dark",
        callback: function (token) {{ window.ipc.postMessage("{capability}" + token); }}
      }});
      var rqdata = {rqdata};
      if (rqdata) hcaptcha.setData(id, {{ rqdata: rqdata }});"#,
                    sitekey = challenge.sitekey,
                ),
            )
        }
        Service::Turnstile => (
            "https://challenges.cloudflare.com/turnstile/v0/api.js?onload=__rustcordCaptcha&render=explicit",
            format!(
                r#"var resets = 0;
      var id = turnstile.render(document.getElementById("c"), {{
        sitekey: "{sitekey}",
        theme: "dark",
        size: "normal",
        retry: "never",
        callback: function (token) {{ window.ipc.postMessage("{capability}" + token); }},
        "error-callback": function () {{
          if (resets < 3) {{ resets++; setTimeout(function () {{ turnstile.reset(id); }}, 3000); }}
          return true;
        }}
      }});"#,
                sitekey = challenge.sitekey,
            ),
        ),
        Service::Recaptcha => (
            "https://recaptcha.net/recaptcha/api.js?onload=__rustcordCaptcha&render=explicit",
            format!(
                r#"grecaptcha.render("c", {{ sitekey: "{sitekey}", theme: "dark", callback: function (token) {{ window.ipc.postMessage("{capability}" + token); }} }});"#,
                sitekey = challenge.sitekey,
            ),
        ),
        // It answers without anything to do in it: only after the person presses the button.
        Service::RecaptchaEnterprise => {
            let label = serde_json::to_string(crate::i18n::tr("I'm not a robot")).unwrap_or_else(|_| "\"OK\"".into());
            let action = challenge.flow.as_ref().and_then(|flow| serde_json::to_string(flow).ok()).map_or_else(|| "undefined".into(), |flow| format!("{{ action: {flow} }}"));
            (
                // (The key is in the script's address: `script` takes it from there.)
                "https://www.google.com/recaptcha/enterprise.js?onload=__rustcordCaptcha&render=",
                format!(
                    r#"grecaptcha.enterprise.ready(function () {{
        var go = document.createElement("button");
        go.textContent = {label};
        go.style.cssText = "padding:12px 24px;border:0;border-radius:8px;background:#5865f2;color:#fff;font:600 14px sans-serif;cursor:pointer";
        go.onclick = function () {{
          go.disabled = true;
          grecaptcha.enterprise.execute("{sitekey}", {action}).then(function (token) {{ window.ipc.postMessage("{capability}" + token); }}, function () {{ window.ipc.postMessage("{capability}!blocked"); }});
        }};
        document.getElementById("c").appendChild(go);
      }});"#,
                    sitekey = challenge.sitekey,
                ),
            )
        }
    }
}

/// The page script: once Discord's (text) page is there, replace it with the
/// service's widget and post the widget's answer back under this session's random
/// prefix.
fn script(challenge: &Challenge, capability: &str) -> String {
    let (src, render) = widget(challenge, capability);
    let key = if challenge.service == Service::RecaptchaEnterprise { challenge.sitekey.as_str() } else { "" };
    format!(
        r#"(function () {{
  if (window.top !== window || location.hostname !== "discord.com") return;
  var start = function () {{
    document.documentElement.innerHTML = "<head><meta name='viewport' content='width=device-width'></head><body style='margin:0;background:#2b2d31;display:flex;align-items:center;justify-content:center;min-height:100vh'><div id='c'></div></body>";
    window.__rustcordCaptcha = function () {{
      {render}
    }};
    var s = document.createElement("script");
    s.src = "{src}{key}";
    s.onerror = function () {{ window.ipc.postMessage("{capability}!blocked"); }};
    document.head.appendChild(s);
  }};
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start); else start();
}})();"#
    )
}

impl CaptchaView {
    pub fn open(parent: &impl HasWindowHandle, challenge: &Challenge, rect: egui::Rect, pixels_per_point: f32) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        crate::linux::web_pages_available()?;
        let (send, answers) = sync_channel(1);
        let capability: String = (0..32).map(|_| format!("{:02x}", rand::random::<u8>())).collect::<String>() + ":";
        let prefix = capability.clone();
        let service = challenge.service;
        let mut context = crate::login_view::page_context();
        let builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_url("https://discord.com/robots.txt")
            .with_user_agent(discord::fingerprint::user_agent())
            .with_incognito(true)
            .with_devtools(false)
            .with_initialization_script(script(challenge, &capability))
            .with_navigation_handler(move |url| {
                let ok = allowed_for(service, &url);
                if !ok {
                    log::warn!("captcha page: blocked navigation to {}", crate::login_view::short(&url));
                }
                ok
            })
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_ipc_handler(move |request| {
                // Only the top page on discord.com, and nothing absurdly long.
                if https_host(&request.uri().to_string()).as_deref() != Some("discord.com") || request.body().len() > 32_768 {
                    return;
                }
                if let Some(answer) = request.body().strip_prefix(&prefix) {
                    let _ = send.try_send(answer.to_string());
                }
            })
            .with_bounds(bounds(rect, pixels_per_point));
        let view = crate::login_view::build_hidden(builder, parent).map_err(|e| crate::i18n::trf("Couldn't open the captcha: {e}", &[("e", &e)]))?;
        Ok(Self { view, _context: context, answers, service: challenge.service })
    }

    /// The solved captcha's answer, once the person has completed it. `Err` if the
    /// widget could not load.
    pub fn answer(&self) -> Option<Result<String, String>> {
        let answer = self.answers.try_recv().ok()?;
        Some(if answer == "!blocked" { Err(crate::i18n::trf("{service}'s script could not be loaded", &[("service", &self.service.name())])) } else { Ok(answer) })
    }

    pub fn set_bounds(&self, rect: egui::Rect, pixels_per_point: f32) {
        let _ = self.view.set_bounds(bounds(rect, pixels_per_point));
    }

    pub fn hide(&self) {
        let _ = self.view.set_visible(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenges_are_read_from_discords_reply_and_nothing_else() {
        let error = r#"Discord returned 400: {"captcha_key":["captcha-required"],"captcha_sitekey":"a9b5fb07-92ff-493f-86fe-352a2803b3df","captcha_service":"hcaptcha","captcha_session_id":"sess","captcha_rqdata":"data","captcha_rqtoken":"tok"}"#;
        let c = Challenge::from_error(error).unwrap();
        assert_eq!((c.service, c.sitekey.as_str()), (Service::HCaptcha, "a9b5fb07-92ff-493f-86fe-352a2803b3df"));
        assert_eq!((c.rqdata.as_deref(), c.rqtoken.as_deref(), c.session_id.as_deref()), (Some("data"), Some("tok"), Some("sess")));
        assert!(Challenge::from_error("Discord returned 403: Missing Permissions").is_none());
        assert!(Challenge::from_error(r#"x {"captcha_sitekey":"a\"; alert(1); \""}"#).is_none());
        assert!(Challenge::from_error(r#"x {"captcha_sitekey":"abc","captcha_service":"recaptcha"}"#).is_some());
        // The script carries the site key and the request data as a JSON string.
        let page = script(&c, "cap:");
        assert!(page.contains(r#"sitekey: "a9b5fb07-92ff-493f-86fe-352a2803b3df""#) && page.contains(r#"var rqdata = "data";"#));
        assert!(page.contains("js.hcaptcha.com") && !page.contains("turnstile"));
        assert!(allowed_navigation("https://newassets.hcaptcha.com/x") && !allowed_navigation("https://example.com/"));
    }

    #[test]
    fn recaptcha_is_the_persons_to_solve() {
        let c = Challenge::from_error(r#"x {"captcha_key":["captcha-required"]}"#).unwrap();
        assert_eq!((c.service, c.sitekey.as_str()), (Service::Recaptcha, RECAPTCHA_KEY));
        assert!(Challenge::from_error(r#"x {"code":50013,"message":"Missing Permissions"}"#).is_none());
        let c = Challenge::from_error(r#"x {"captcha_sitekey":"6Lk","captcha_service":"recaptcha_enterprise","user_flow":"a"}"#).unwrap();
        let page = script(&c, "cap:");
        assert!(page.contains("render=6Lk\"") && page.find("go.onclick").unwrap() < page.find("enterprise.execute").unwrap());
        assert!(allowed_for(c.service, "https://www.google.com/recaptcha/enterprise/bframe"));
        assert!(!allowed_for(c.service, "https://accounts.google.com/") && !allowed_for(Service::HCaptcha, "https://www.google.com/"));
    }

    #[test]
    fn turnstile_challenges_get_cloudflares_widget() {
        // Discord's reply from issue #234 (DMs to someone new), with its values shortened.
        let error = r#"Message failed to send: Discord returned 400: {"captcha_key":["captcha-required"],"captcha_sitekey":"0x4AAAAAAAkL","captcha_service":"turnstile","captcha_session_id":"sess","captcha_rqdata":"data","captcha_rqtoken":"tok"}"#;
        let c = Challenge::from_error(error).unwrap();
        assert_eq!((c.service, c.sitekey.as_str(), c.rqtoken.as_deref(), c.session_id.as_deref()), (Service::Turnstile, "0x4AAAAAAAkL", Some("tok"), Some("sess")));
        let page = script(&c, "cap:");
        assert!(page.contains("https://challenges.cloudflare.com/turnstile/v0/api.js?onload=__rustcordCaptcha&render=explicit"));
        assert!(page.contains(r#"sitekey: "0x4AAAAAAAkL""#) && page.contains(r#"retry: "never""#));
        // Turnstile takes no request data, and nothing of hCaptcha's is loaded.
        assert!(!page.contains("rqdata") && !page.contains("hcaptcha"));
        assert!(allowed_navigation("https://challenges.cloudflare.com/cdn-cgi/challenge-platform/x"));
        assert!(!allowed_navigation("https://cloudflare.com/") && !allowed_navigation("https://challenges.cloudflare.com.example.com/"));
    }
}
