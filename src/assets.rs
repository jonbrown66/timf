use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// Icons are compiled in so the panel works from any working directory.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes = match path {
            "icons/pin.svg" => include_bytes!("../assets/icons/pin.svg").as_slice(),
            "icons/minimize.svg" => include_bytes!("../assets/icons/minimize.svg").as_slice(),
            "icons/settings.svg" => include_bytes!("../assets/icons/settings.svg").as_slice(),
            "icons/close.svg" => include_bytes!("../assets/icons/close.svg").as_slice(),
            "icons/list.svg" => include_bytes!("../assets/icons/list.svg").as_slice(),
            "icons/summary.svg" => include_bytes!("../assets/icons/summary.svg").as_slice(),
            "icons/play.svg" => include_bytes!("../assets/icons/play.svg").as_slice(),
            "icons/pause.svg" => include_bytes!("../assets/icons/pause.svg").as_slice(),
            "icons/stop.svg" => include_bytes!("../assets/icons/stop.svg").as_slice(),
            "icons/plus.svg" => include_bytes!("../assets/icons/plus.svg").as_slice(),
            "icons/copy.svg" => include_bytes!("../assets/icons/copy.svg").as_slice(),
            "icons/download.svg" => include_bytes!("../assets/icons/download.svg").as_slice(),
            "icons/chevron-down.svg" => {
                include_bytes!("../assets/icons/chevron-down.svg").as_slice()
            }
            "icons/chevron-right.svg" => {
                include_bytes!("../assets/icons/chevron-right.svg").as_slice()
            }
            "icons/chevron-left.svg" => {
                include_bytes!("../assets/icons/chevron-left.svg").as_slice()
            }
            "icons/refresh.svg" => include_bytes!("../assets/icons/refresh.svg").as_slice(),
            "icons/check.svg" => include_bytes!("../assets/icons/check.svg").as_slice(),
            "icons/sliders.svg" => include_bytes!("../assets/icons/sliders.svg").as_slice(),
            "icons/wave.svg" => include_bytes!("../assets/icons/wave.svg").as_slice(),
            "icons/slash.svg" => include_bytes!("../assets/icons/slash.svg").as_slice(),
            "icons/monitor.svg" => include_bytes!("../assets/icons/monitor.svg").as_slice(),
            "icons/microphone.svg" => include_bytes!("../assets/icons/microphone.svg").as_slice(),
            "icons/users.svg" => include_bytes!("../assets/icons/users.svg").as_slice(),
            "icons/user.svg" => include_bytes!("../assets/icons/user.svg").as_slice(),
            "icons/history.svg" => include_bytes!("../assets/icons/history.svg").as_slice(),
            "icons/translate.svg" => include_bytes!("../assets/icons/translate.svg").as_slice(),
            "icons/document.svg" => include_bytes!("../assets/icons/document.svg").as_slice(),
            "icons/folder.svg" => include_bytes!("../assets/icons/folder.svg").as_slice(),
            "icons/arrow-right.svg" => include_bytes!("../assets/icons/arrow-right.svg").as_slice(),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
