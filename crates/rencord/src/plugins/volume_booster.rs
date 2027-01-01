//! VolumeBooster changes the local playback ceiling. The saved per-person
//! settings stay in voice.json, including while the plugin is switched off.

use crate::{Plugin, PluginMeta, SettingDef};

pub const ID: &str = "VolumeBooster";

pub struct VolumeBooster;

impl Plugin for VolumeBooster {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: ID,
            name: ID,
            description: "Turn people and streams up past 200% with clipping protection.",
            authors: &["RustCord"],
            vencord_equivalent: Some(ID),
            default_enabled: false,
        }
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select("highestVolume", "Highest volume", "Applies only on this device.", "400",
            &[("300", "300%"), ("400", "400%"), ("500", "500%")])]
    }
}

pub fn highest(value: &str) -> u16 {
    match value {
        "300" => 300,
        "500" => 500,
        _ => 400,
    }
}

#[test]
fn only_offered_limits_are_used() {
    assert_eq!(highest("300"), 300);
    assert_eq!(highest("500"), 500);
    for text in ["400", "", "900", "-1"] {
        assert_eq!(highest(text), 400);
    }
}
