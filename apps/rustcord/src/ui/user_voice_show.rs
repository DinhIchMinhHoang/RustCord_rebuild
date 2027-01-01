//! UserVoiceShow: a speaker beside the names of people in a voice channel.

use eframe::egui::{self, pos2, vec2, Align2, Rect, Response, Ui};
use rencord::plugins::user_voice_show::ID;

use crate::app::RustCord;
use crate::style::{icon, icon_font, Theme};
use discord::Id;

/// The room the speaker takes after a name.
pub(super) const SPEAKER: f32 = 19.0;

impl RustCord {
    /// The voice channel `user` is in, if you can see it.
    /// `list`: the setting of the list it is for.
    pub(super) fn shown_voice(&self, user: Id, list: &str) -> Option<Id> {
        self.rencord.enabled(ID).filter(|p| p.settings.bool(list))?;
        let channel = self.store.voice_channel_of(user)?;
        self.store.channels.get(&channel).filter(|c| self.store.can_view(c)).map(|c| c.id)
    }

    /// Its speaker, `x` its left edge. `row`: the row's response, for the tooltip.
    pub(super) fn paint_speaker(&self, ui: &Ui, painter: &egui::Painter, x: f32, y: f32, channel: Id, t: &Theme, row: &Response) {
        let rect = Rect::from_center_size(pos2(x + 7.0, y), vec2(14.0, 14.0));
        painter.text(rect.center(), Align2::CENTER_CENTER, icon::VOICE, icon_font(14.0), t.text_muted);
        if ui.rect_contains_pointer(rect.expand(2.0)) {
            let name = self.store.channel_name(channel);
            let guild = self.store.channels.get(&channel).and_then(|c| c.guild_id).and_then(|g| self.store.guilds.get(&g)).map(|g| g.guild.name.clone());
            row.clone().on_hover_text(match guild {
                Some(guild) => crate::i18n::trf("In voice: {channel} ({server})", &[("channel", &name), ("server", &guild)]),
                None => crate::i18n::tr("In voice").to_string(),
            });
        }
    }
}
