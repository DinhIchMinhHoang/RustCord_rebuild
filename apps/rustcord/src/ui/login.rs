//! Login screen: Discord's own login page (`login_view`) fills the window
//! under the title bar, with a notice bar above it when there is something to say.

use crate::app::RustCord;
use crate::updater::Status;
use eframe::egui::{self, vec2, Align2, CentralPanel, Color32, Frame, Rect, RichText, Sense, Stroke, UiBuilder};

/// Discord's notice bar: 36 px, 14 px medium text, centred.
const NOTICE: f32 = 36.0;

/// What the update bar's button does.
#[derive(Debug, PartialEq)]
enum Action {
    Restart,
    Open(String),
}

/// The update bar for the updater's status: its text and button, if any.
fn update_banner(status: &Status) -> Option<(String, Option<Action>)> {
    use crate::i18n::{tr, trf};
    Some(match status {
        Status::Idle | Status::Checking | Status::UpToDate(_) | Status::CheckFailed(_) => return None,
        Status::Downloading { version, done, total } => (format!("{} {}%", trf("RustCord {version} is downloading\u{2026}", &[("version", version)]), done * 100 / (*total).max(1)), None),
        Status::Installing(version) => (trf("Installing RustCord {version}\u{2026}", &[("version", version)]), None),
        Status::Ready(version) => (trf("RustCord {version} is installed. Restart to finish.", &[("version", version)]), Some(Action::Restart)),
        Status::Available(version) => (trf("RustCord {version} is out", &[("version", version)]), Some(Action::Open(crate::updater::release_page(version)))),
        Status::Failed(_) => (tr("Couldn't update").to_string(), Some(Action::Open(crate::updater::LATEST_PAGE.to_string()))),
    })
}

impl RustCord {
    pub fn login_ui(&mut self, ctx: &egui::Context) {
        let t = self.theme.clone();
        let update = self.updater.as_mut().and_then(|u| {
            u.check_early();
            let status = u.status();
            let fill = match status {
                Status::Ready(_) => super::updates::GREEN,
                Status::Failed(_) => t.danger,
                _ => t.accent,
            };
            update_banner(&status).map(|(text, action)| (text, action, fill))
        });
        CentralPanel::default().frame(Frame::none().fill(t.bg_tertiary)).show(ctx, |ui| {
            let mut area = ui.max_rect();
            // Adding an account: a bar that says so, whose × goes back to the
            // running one, or to the saved ones.
            let choosing = self.login.choose;
            let back = self.adding_account || !choosing && self.account.is_none() && !self.accounts.list.is_empty();
            let slow = self.login.slow_notice && self.login.notice.is_none() && !choosing;
            let adding = back && self.login.notice.is_none() && !slow;
            let notice = self.login.notice.clone().or_else(|| {
                let text = if slow {
                    "Discord's login page is taking a long time to load. If it stays empty, check that discord.com opens in your browser."
                } else if adding {
                    "Log in to add an account"
                } else {
                    return None;
                };
                Some(crate::i18n::tr(text).to_string())
            });
            if let Some(text) = notice {
                // (A slow page can be loaded again: a button after the text.)
                let again = if slow { 12.0 + super::button::notice_button_width(ui, "Try Again") } else { 0.0 };
                // (A long notice wraps, and the bar grows to fit it.)
                let galley = ui.painter().layout(text, crate::style::medium(14.0), Color32::WHITE, (area.width() - 2.0 * NOTICE - again).max(100.0));
                let bar = Rect::from_min_size(area.min, vec2(area.width(), NOTICE.max(galley.size().y + 18.0)));
                area.min.y = bar.bottom();
                ui.painter().rect_filled(bar, 0.0, if adding { t.accent } else { t.danger });
                let text_rect = Align2::CENTER_CENTER.anchor_size(bar.center() - vec2(again / 2.0, 0.0), galley.size());
                ui.painter().galley(text_rect.min, galley, Color32::WHITE);
                if slow {
                    let rect = Rect::from_min_size(egui::pos2(text_rect.right() + 12.0, bar.center().y - 12.0), vec2(again, 24.0));
                    let button = ui.allocate_new_ui(UiBuilder::new().max_rect(rect), |ui| super::button::notice_button(ui, "Try Again", Color32::WHITE, crate::style::rgba(255, 255, 255, 40)));
                    if button.inner.clicked() {
                        self.retire_login_view();
                    }
                }
                let close = Rect::from_center_size(egui::pos2(bar.right() - NOTICE / 2.0, bar.center().y), vec2(24.0, 24.0));
                let b = ui.interact(close, egui::Id::new("login_notice_close"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                let c = if b.hovered() { Color32::WHITE } else { crate::style::rgba(255, 255, 255, 200) };
                let (m, h) = (ui.painter().round_pos_to_pixels(close.center()), 4.5);
                ui.painter().line_segment([m + vec2(-h, -h), m + vec2(h, h)], Stroke::new(1.5_f32, c));
                ui.painter().line_segment([m + vec2(-h, h), m + vec2(h, -h)], Stroke::new(1.5_f32, c));
                if b.clicked() {
                    if slow {
                        self.login.slow_notice = false;
                    } else if self.adding_account {
                        self.cancel_add_account();
                    } else {
                        self.login.notice = None;
                        if back {
                            self.choose_account();
                        }
                    }
                }
            }
            // The update bar, under that one. (Both shrink `area`: the login
            // page's native view draws over anything egui puts inside it.)
            if let Some((text, action, fill)) = update {
                let label = action.as_ref().map(|a| if *a == Action::Restart { "Restart" } else { "Open Releases" });
                let button_width = label.map_or(0.0, |l| super::button::notice_button_width(ui, l));
                let extra = if label.is_some() { 12.0 + button_width } else { 0.0 };
                let galley = ui.painter().layout(text, crate::style::medium(14.0), Color32::WHITE, (area.width() - 2.0 * NOTICE - extra).max(100.0));
                let bar = Rect::from_min_size(area.min, vec2(area.width(), NOTICE.max(galley.size().y + 18.0)));
                area.min.y = bar.bottom();
                ui.painter().rect_filled(bar, 0.0, fill);
                let text_rect = Align2::CENTER_CENTER.anchor_size(bar.center() - vec2(extra / 2.0, 0.0), galley.size());
                ui.painter().galley(text_rect.min, galley, Color32::WHITE);
                if let (Some(action), Some(label)) = (action, label) {
                    let rect = Rect::from_min_size(egui::pos2(text_rect.right() + 12.0, bar.center().y - 12.0), vec2(button_width, 24.0));
                    let button = ui.allocate_new_ui(UiBuilder::new().max_rect(rect), |ui| super::button::notice_button(ui, label, Color32::WHITE, crate::style::rgba(255, 255, 255, 40)));
                    if button.inner.clicked() {
                        match action {
                            Action::Restart => {
                                // (During a call it asks first, and the login
                                // page would cover the question.)
                                if self.adding_account {
                                    self.cancel_add_account();
                                }
                                self.install_update(ui.ctx());
                            }
                            Action::Open(url) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
                        }
                    }
                }
            }
            if self.login.choose {
                // (A page still open from "Add an account" goes.)
                self.login.webview_rect = None;
                self.retire_login_view();
                self.choose_account_ui(ui, area);
                return;
            }
            match self.login.open_error.clone() {
                // WebView2 couldn't start: say so, and offer another go (and,
                // where it isn't installed, Microsoft's installer first).
                Some(err) => {
                    self.login.webview_rect = None;
                    let no_runtime = self.login.no_runtime;
                    let rect = Rect::from_center_size(area.center(), vec2(area.width().min(440.0), if no_runtime { 320.0 } else { 160.0 }));
                    ui.allocate_new_ui(UiBuilder::new().max_rect(rect), |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(crate::style::bold(crate::i18n::tr("Couldn't open the login page")).size(20.0).color(t.header_primary));
                            ui.add_space(8.0);
                            let detail = if no_runtime {
                                crate::i18n::tr("Discord's login page needs Microsoft's WebView2 Runtime, which isn't on this PC. Install it, then choose Try Again.").to_string()
                            } else {
                                err
                            };
                            ui.label(RichText::new(detail).size(14.0).color(t.header_secondary));
                            if no_runtime {
                                ui.add_space(8.0);
                                let hint = crate::i18n::tr("If the installer says it is already installed, remove or repair \"Microsoft Edge WebView2 Runtime\" in Windows Settings > Apps, or run the offline \"Evergreen Standalone Installer\". Then restart your PC.");
                                ui.label(RichText::new(hint).size(14.0).color(t.header_secondary));
                            }
                            ui.add_space(16.0);
                            if no_runtime {
                                if super::button::Button::primary("Get WebView2").show(ui, &t).clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(crate::login_view::RUNTIME_DOWNLOAD));
                                }
                                ui.add_space(8.0);
                            }
                            let again = if no_runtime { super::button::Button::secondary("Try Again") } else { super::button::Button::primary("Try Again") };
                            if again.show(ui, &t).clicked() {
                                #[cfg(windows)]
                                if no_runtime {
                                    crate::login_view::find_runtime();
                                }
                                self.login.open_error = None;
                                self.login.no_runtime = false;
                            }
                        });
                    });
                }
                None => self.login.webview_rect = Some(area),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_update_bar_follows_the_status() {
        let v = || "9.9.9".to_string();
        assert!(update_banner(&Status::Idle).is_none());
        assert!(update_banner(&Status::Checking).is_none());
        assert!(update_banner(&Status::UpToDate(chrono::Local::now())).is_none());
        let (text, action) = update_banner(&Status::Downloading { version: v(), done: 1, total: 4 }).unwrap();
        assert!(text.ends_with("25%") && action.is_none(), "{text}");
        assert_eq!(update_banner(&Status::Ready(v())).unwrap().1, Some(Action::Restart));
        assert_eq!(update_banner(&Status::Available(v())).unwrap().1, Some(Action::Open(crate::updater::release_page("9.9.9"))));
        assert_eq!(update_banner(&Status::Failed("x".into())).unwrap().1, Some(Action::Open(crate::updater::LATEST_PAGE.into())));
    }
}
