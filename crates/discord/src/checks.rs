//! What Discord wants done before it takes a request: a captcha, or a sign that
//! it is really you (a code, a passkey, the password). Discord's own client
//! deals with it in one place, whatever the request is: a window opens, and the
//! same request goes out again with the answer. Here the request waits for that
//! in [`Passing::after`], and whoever made it only hears how it ended.

use crate::http::{path_shape, Http};
use reqwest::Method;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// Discord's error code for a request that needs multi-factor authentication.
const MFA_REQUIRED: u64 = 60003;
/// The one for an answer to it that isn't right.
const MFA_INVALID: u64 = 60008;
/// The ones for an account, or a server, whose features Discord has limited.
const ACCOUNT_LIMITED: std::ops::RangeInclusive<u64> = 340_000..=349_999;
const SERVER_LIMITED: std::ops::RangeInclusive<u64> = 400_000..=409_999;
/// A limited account opened a DM, or sent a friend request.
const NO_NEW_DMS: u64 = 20026;
const NO_FRIEND_REQUESTS: u64 = 40068;
/// How many captchas one request is worth. Some solve themselves: if Discord
/// took none of them, the request would go round for ever.
const MOST_CAPTCHAS: u32 = 5;

/// What Discord wants first.
#[derive(Clone, Debug, PartialEq)]
pub enum Wanted {
    /// A captcha: Discord's answer says which.
    Captcha(Value),
    /// To know that it is you, in one of these ways.
    Verify { ticket: String, ways: Vec<Way> },
}

/// A way to show that it is you: "totp", "sms", "password", "backup" or
/// "webauthn" (a passkey, with what it has to sign).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Way {
    pub kind: String,
    pub challenge: Option<String>,
}

impl Wanted {
    /// Read it out of a refusal, as Discord's client does for every request.
    pub(crate) fn read(status: u16, body: &Value) -> Option<Self> {
        let captcha = !matches!(&body["captcha_key"], Value::Null | Value::Bool(false));
        if status == 400 && captcha {
            return Some(Self::Captcha(body.clone()));
        }
        if status != 401 || body["code"].as_u64() != Some(MFA_REQUIRED) {
            return None;
        }
        let ticket = body["mfa"]["ticket"].as_str()?.to_string();
        let way = |way: &Value| {
            Some(Way {
                kind: way["type"].as_str()?.to_string(),
                challenge: way["challenge"].as_str().map(String::from),
            })
        };
        Some(Self::Verify {
            ticket,
            ways: body["mfa"]["methods"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(way)
                .collect(),
        })
    }
}

pub use crate::model::CaptchaAnswer;

/// What the person did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proof {
    Captcha(CaptchaAnswer),
    /// `kind` as in [`Way`]; `data`: the code, the password, or the passkey's
    /// answer.
    Verify {
        kind: String,
        data: String,
    },
}

/// A request as it goes out. (Its body can hold a password: never log it.)
#[derive(Clone, PartialEq)]
pub struct Request {
    pub method: Method,
    pub path: String,
    pub body: Option<Value>,
}

/// A request that waits for the person. Dropping it gives the request up.
pub struct Check {
    pub id: u64,
    pub wanted: Wanted,
    pub request: Request,
    /// Discord didn't take the captcha solved just before.
    pub again: bool,
    proof: UnboundedSender<(Proof, Option<Request>)>,
}

impl Check {
    pub fn prove(&self, proof: Proof) {
        self.prove_for(proof, None);
    }

    /// [`Check::prove`], and `renewed` goes out in the request's place: it
    /// was made from something that has changed since.
    pub fn prove_for(&self, proof: Proof, renewed: Option<Request>) {
        let _ = self.proof.send((proof, renewed));
    }

    /// Nobody waits for it any more: Discord has taken the request, or it
    /// failed for another reason.
    pub fn is_over(&self) -> bool {
        self.proof.is_closed()
    }

    /// A check that no request waits for: what the person does comes out of
    /// the receiver.
    pub fn alone(wanted: Wanted, method: Method, path: &str) -> (Self, Proofs) {
        let (proof, proofs) = unbounded_channel();
        let request = Request {
            method,
            path: path.into(),
            body: None,
        };
        (
            Self {
                id: next_id(),
                wanted,
                request,
                again: false,
                proof,
            },
            proofs,
        )
    }
}

/// For whoever shows the windows (see [`Http::on_check`]).
pub enum News {
    /// A request waits for this.
    Asked(Check),
    /// That wasn't right, and why. The request still waits: for `wanted` from
    /// now on, if there is one.
    Refused {
        id: u64,
        why: String,
        wanted: Option<Wanted>,
    },
    /// A request was refused because Discord has limited what you can do.
    Limited(Limit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Account,
    Server(Option<crate::model::Id>),
}

impl Limit {
    fn read(status: u16, body: &Value) -> Option<Self> {
        let code = body["code"].as_u64()?;
        match status {
            400..=499
                if ACCOUNT_LIMITED.contains(&code)
                    || matches!(code, NO_NEW_DMS | NO_FRIEND_REQUESTS) =>
            {
                Some(Self::Account)
            }
            403 if SERVER_LIMITED.contains(&code) => Some(Self::Server(
                crate::model::Id::from_value(&body["guild_id"]),
            )),
            _ => None,
        }
    }
}

/// The person closed the window: the request wasn't sent again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GivenUp {
    Captcha,
    Verify,
}

impl std::fmt::Display for GivenUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Captcha => "Discord wanted a captcha",
            Self::Verify => "Multi-factor authentication cancelled",
        })
    }
}

impl std::error::Error for GivenUp {}

impl GivenUp {
    pub fn of(e: &anyhow::Error) -> Option<Self> {
        e.downcast_ref::<Self>().copied()
    }
}

/// How many times Discord has wanted something first since the start.
static ASKED: AtomicU64 = AtomicU64::new(0);

pub fn asked_count() -> u64 {
    ASKED.load(Relaxed)
}

fn next_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Relaxed) + 1
}

/// What to do with a request Discord has answered.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// That is its answer.
    Done,
    /// Send it again, with [`Passing::headers`].
    Again,
    GivenUp(GivenUp),
}

/// One request on its way past Discord's checks.
pub(crate) struct Passing<'a> {
    http: &'a Http,
    pub request: Request,
    /// Its extra headers, those of the checks passed so far among them.
    pub headers: Vec<(&'static str, String)>,
    /// It has gone out with a captcha's answer.
    solved: bool,
    /// How many captchas it has met.
    captchas: u32,
    /// The verification window that is open for it.
    open: Option<Open>,
}

struct Open {
    id: u64,
    ticket: String,
    proofs: Proofs,
}

/// What the person did, and the request that goes out in the first one's place
/// (see [`Check::prove_for`]).
type Proofs = UnboundedReceiver<(Proof, Option<Request>)>;

impl<'a> Passing<'a> {
    pub fn new(http: &'a Http, request: Request, headers: Vec<(&'static str, String)>) -> Self {
        Self {
            http,
            request,
            headers,
            solved: false,
            captchas: 0,
            open: None,
        }
    }

    /// Discord answered (0 if it couldn't be reached). If it wants something
    /// first, wait for the person to do it.
    pub async fn after(&mut self, status: u16, body: &Value) -> Next {
        let Some(tell) = self.http.checks() else {
            return Next::Done;
        };
        let wanted = Wanted::read(status, body);
        if let Some(open) = &mut self.open {
            if matches!(body["code"].as_u64(), Some(MFA_REQUIRED | MFA_INVALID)) {
                if let Some(Wanted::Verify { ticket, .. }) = &wanted {
                    open.ticket.clone_from(ticket);
                }
                tell(News::Refused {
                    id: open.id,
                    why: Http::error_message(body),
                    wanted,
                });
                return self.verified().await;
            }
            // (Its window goes with it.)
            self.open = None;
        }
        if let Some(limit) = Limit::read(status, body) {
            log::warn!(
                "http: Discord has limited this: {limit:?}, on {}",
                self.shape()
            );
            tell(News::Limited(limit));
        }
        match wanted {
            None => Next::Done,
            Some(wanted @ Wanted::Captcha(_)) => self.captcha(wanted).await,
            // (For the code to the phone: its window would wait behind the one that wants the code.)
            Some(Wanted::Verify { .. }) if self.request.path.starts_with("/auth/mfa/") => {
                Next::Done
            }
            Some(Wanted::Verify { ticket, ways }) => {
                let wanted = Wanted::Verify {
                    ticket: ticket.clone(),
                    ways,
                };
                let (id, proofs) = self.ask(wanted, tell);
                self.open = Some(Open { id, ticket, proofs });
                self.verified().await
            }
        }
    }

    /// Opens the window for it.
    fn ask(&mut self, wanted: Wanted, tell: &(dyn Fn(News) + Send + Sync)) -> (u64, Proofs) {
        ASKED.fetch_add(1, Relaxed);
        let what = match &wanted {
            Wanted::Captcha(_) => "a captcha",
            Wanted::Verify { .. } => "a verification",
        };
        log::info!("http: Discord wants {what} for {}", self.shape());
        let (proof, proofs) = unbounded_channel();
        let id = next_id();
        tell(News::Asked(Check {
            id,
            wanted,
            request: self.request.clone(),
            again: std::mem::take(&mut self.solved),
            proof,
        }));
        (id, proofs)
    }

    /// Wait for the captcha's answer.
    async fn captcha(&mut self, wanted: Wanted) -> Next {
        let Some(tell) = self.http.checks() else {
            return Next::Done;
        };
        self.captchas += 1;
        if self.captchas > MOST_CAPTCHAS {
            log::warn!("http: Discord takes no captcha for {}", self.shape());
            return Next::GivenUp(GivenUp::Captcha);
        }
        let (_, mut proofs) = self.ask(wanted, tell);
        let Some((
            Proof::Captcha(CaptchaAnswer {
                key,
                rqtoken,
                session_id,
            }),
            renewed,
        )) = proofs.recv().await
        else {
            return Next::GivenUp(GivenUp::Captcha);
        };
        self.solved = true;
        self.renew(renewed);
        for (name, value) in [
            ("X-Captcha-Key", Some(key)),
            ("X-Captcha-Rqtoken", rqtoken),
            ("X-Captcha-Session-Id", session_id),
        ] {
            self.set(name, value);
        }
        Next::Again
    }

    /// Wait for a proof that Discord takes.
    async fn verified(&mut self) -> Next {
        while let (Some(open), Some(tell)) = (&mut self.open, self.http.checks()) {
            let Some((Proof::Verify { kind, data }, renewed)) = open.proofs.recv().await else {
                break;
            };
            match self.http.finish_mfa(&open.ticket, &kind, &data).await {
                // The window was closed meanwhile: nothing is to be done with it any more.
                _ if open.proofs.is_closed() => break,
                Ok(token) => {
                    self.set("X-Discord-MFA-Authorization", Some(token));
                    self.renew(renewed);
                    return Next::Again;
                }
                Err(why) => tell(News::Refused {
                    id: open.id,
                    why,
                    wanted: None,
                }),
            }
        }
        self.open = None;
        Next::GivenUp(GivenUp::Verify)
    }

    fn renew(&mut self, renewed: Option<Request>) {
        if let Some(request) = renewed {
            self.request = request;
        }
    }

    /// For the log.
    fn shape(&self) -> String {
        format!("{} {}", self.request.method, path_shape(&self.request.path))
    }

    fn set(&mut self, name: &'static str, value: Option<String>) {
        self.headers.retain(|(other, _)| *other != name);
        self.headers.extend(value.map(|value| (name, value)));
    }
}

impl Http {
    /// The proof goes to Discord; what it gives for it, or why it doesn't.
    async fn finish_mfa(&self, ticket: &str, kind: &str, data: &str) -> Result<String, String> {
        let body = Some(json!({ "ticket": ticket, "mfa_type": kind, "data": data }));
        let request = Request {
            method: Method::POST,
            path: "/mfa/finish".into(),
            body,
        };
        // (Discord can want a captcha for this one as well.)
        let mut passing = Passing::new(self, request, Vec::new());
        loop {
            let (status, answer) = self
                .request_once(&passing.request, &passing.headers)
                .await
                .map_err(|e| format!("{e:#}"))?;
            if let Some(wanted @ Wanted::Captcha(_)) = Wanted::read(status, &answer) {
                match passing.captcha(wanted).await {
                    Next::Again => continue,
                    Next::GivenUp(e) => return Err(e.to_string()),
                    Next::Done => {}
                }
            }
            return answer["token"]
                .as_str()
                .map(String::from)
                .ok_or_else(|| Self::error_message(&answer));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_discord_wants_is_read_like_its_client_reads_it() {
        let captcha = json!({ "captcha_key": ["captcha-required"], "captcha_service": "hcaptcha", "captcha_sitekey": "s" });
        assert_eq!(
            Wanted::read(400, &captcha),
            Some(Wanted::Captcha(captcha.clone()))
        );
        assert_eq!(Wanted::read(403, &captcha), None);
        let mfa = json!({ "message": "Two factor is required for this operation", "code": 60003, "mfa": { "ticket": "t", "methods": [
            { "type": "webauthn", "challenge": "{\"publicKey\":{}}" }, { "type": "totp" }, { "type": "backup", "backup_codes_allowed": true }, {},
        ] } });
        let way = |kind: &str, challenge: Option<&str>| Way {
            kind: kind.into(),
            challenge: challenge.map(Into::into),
        };
        let ways = vec![
            way("webauthn", Some("{\"publicKey\":{}}")),
            way("totp", None),
            way("backup", None),
        ];
        assert_eq!(
            Wanted::read(401, &mfa),
            Some(Wanted::Verify {
                ticket: "t".into(),
                ways
            })
        );
        // The old answer, without a ticket, and a login that is over.
        assert_eq!(
            Wanted::read(
                401,
                &json!({ "message": "Two factor is required", "code": 60003 })
            ),
            None
        );
        assert_eq!(
            Wanted::read(401, &json!({ "message": "401: Unauthorized", "code": 0 })),
            None
        );
        assert_eq!(
            Wanted::read(
                400,
                &json!({ "message": "Invalid Form Body", "code": 50035 })
            ),
            None
        );
    }

    /// The request goes out again only with what the person did, and is given
    /// up when its window is closed. (No request is made here.)
    #[tokio::test]
    async fn a_captcha_waits_for_the_person() {
        let captcha = json!({ "captcha_key": ["captcha-required"], "captcha_sitekey": "s" });
        for solves in [true, false] {
            let http = Http::new(None);
            http.on_check(move |news| {
                if let News::Asked(check) = news {
                    if solves {
                        check.prove(Proof::Captcha(CaptchaAnswer { key: "k".into(), rqtoken: Some("r".into()), session_id: None }));
                    }
                }
            });
            let request = Request { method: Method::POST, path: "/a".into(), body: None };
            let mut passing = Passing::new(&http, request, Vec::new());
            let next = passing.after(400, &captcha).await;
            if solves {
                assert_eq!(next, Next::Again);
                assert_eq!(passing.headers, [("X-Captcha-Key", "k".to_string()), ("X-Captcha-Rqtoken", "r".to_string())]);
            } else {
                assert_eq!(next, Next::GivenUp(GivenUp::Captcha));
            }
        }
    }
}
