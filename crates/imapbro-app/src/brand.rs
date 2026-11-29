//! What the app is called and how its mark looks, in one place.

use std::sync::{Arc, OnceLock};

use gpui_kit::{App, Image, ImageFormat, ImageSource, Img, Styled as _, img, px};

/// Where the app's help lives.
pub const HELP_URL: &str = "http://imapbro.com/help";

/// How tall the window's title bar is: a fifth taller than the component's
/// own, so the mark has room.
pub const TITLE_BAR_HEIGHT: f32 = 41.;

/// The drawings of the mark: a detailed one and one for small sizes, each
/// for a light and for a dark window.
const LARGE: &[u8] = include_bytes!("../assets/icon/imapbro.svg");
const LARGE_ON_DARK: &[u8] = include_bytes!("../assets/icon/imapbro-dark.svg");
const SMALL: &[u8] = include_bytes!("../assets/icon/imapbro-small.svg");
const SMALL_ON_DARK: &[u8] = include_bytes!("../assets/icon/imapbro-small-dark.svg");

/// Sizes up to this many pixels use the simplified drawing.
const SMALL_UP_TO: f32 = 32.;

fn drawing(small: bool, dark: bool) -> Arc<Image> {
    static DRAWINGS: [OnceLock<Arc<Image>>; 4] = [const { OnceLock::new() }; 4];
    let (slot, bytes) = match (small, dark) {
        (false, false) => (0, LARGE),
        (false, true) => (1, LARGE_ON_DARK),
        (true, false) => (2, SMALL),
        (true, true) => (3, SMALL_ON_DARK),
    };
    DRAWINGS[slot]
        .get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Svg, bytes.to_vec())))
        .clone()
}

/// The app's mark, `size` pixels square, as it suits a light or dark window.
pub fn mark(size: f32, dark: bool) -> Img {
    img(ImageSource::Image(drawing(size <= SMALL_UP_TO, dark))).size(px(size))
}

/// Opens the help in the browser, unless the app was told to open nothing.
pub fn open_help(cx: &mut App) {
    if std::env::var_os(crate::NO_OPEN_VARIABLE).is_none() {
        cx.open_url(HELP_URL);
    }
}
