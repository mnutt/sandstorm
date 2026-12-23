use serde::Deserialize;
#[derive(Deserialize)]
pub struct View {
    #[serde(default)]
    pub owned: bool,
    #[serde(default, rename = "backupWarning")]
    pub backup_warning: String,
    #[serde(default)]
    pub lease: String,
    #[serde(rename = "grainId")]
    pub grain_id: String,
    pub origin: String,
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, rename = "ownerTitle")]
    pub owner_title: String,
    #[serde(default, rename = "iconSrc")]
    pub icon_src: String,
    #[serde(default, rename = "pinIconSrc")]
    pub pin_icon_src: String,
    #[serde(default, rename = "mainHref")]
    pub main_href: String,
}
