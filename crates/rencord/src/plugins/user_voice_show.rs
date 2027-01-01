//! Port of Vencord's UserVoiceShow: a speaker beside the names of people who
//! are in a voice channel. It only reads voice states already received.

use crate::{Plugin, PluginMeta, SettingDef};

pub const ID: &str = "UserVoiceShow";

pub struct UserVoiceShow;

impl Plugin for UserVoiceShow {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "A speaker beside the names of people who are in a voice channel you can see; the channel is in its tooltip.",
            authors: &["RustCord"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![
            SettingDef::bool("showInMemberList", "Member list", "Show it in the member list.", true),
            SettingDef::bool("showInDms", "Direct messages", "Show it in the list of direct messages.", true),
        ]
    }
}
