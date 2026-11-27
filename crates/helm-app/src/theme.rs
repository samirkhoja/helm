//! "Helm Ember": a warm, calm dark palette.
//!
//! Warm charcoal surfaces with low-saturation, earthy status colors. Status
//! colors are named for what they mean, not their hue, and every state is
//! also shown with an icon and a word.

use gpui_kit::component::{Theme, ThemeMode, ThemeTokens};
use gpui_kit::{App, Hsla, rgb, rgba};

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

fn hexa(value: u32) -> Hsla {
    rgba(value).into()
}

/// Colors Helm uses directly, beyond the component theme.
pub mod palette {
    use super::*;

    /// The thread area behind the transcript.
    pub fn base() -> Hsla {
        hex(0x1b1a18)
    }
    /// Sidebar and rail.
    pub fn panel() -> Hsla {
        hex(0x171614)
    }
    /// Composer, cards and other raised surfaces.
    pub fn panel_raised() -> Hsla {
        hex(0x22211f)
    }
    pub fn hover() -> Hsla {
        hex(0x252321)
    }
    pub fn selected() -> Hsla {
        hex(0x2b2926)
    }
    pub fn hairline() -> Hsla {
        hexa(0xffeed614)
    }
    pub fn text() -> Hsla {
        hex(0xece7de)
    }
    pub fn muted() -> Hsla {
        hex(0xb5aea3)
    }
    pub fn subtle() -> Hsla {
        hex(0x9a9488)
    }
    /// Clay: links, selection and focus.
    pub fn accent() -> Hsla {
        hex(0xd9a07f)
    }
    /// An agent is working (dusty blue).
    pub fn running() -> Hsla {
        hex(0x8fa9c4)
    }
    /// Something waits on you (ochre).
    pub fn attention() -> Hsla {
        hex(0xd6a85c)
    }
    /// Waiting for review (muted lavender).
    pub fn review() -> Hsla {
        hex(0xb3a6cf)
    }
    /// Finished or added (sage).
    pub fn success() -> Hsla {
        hex(0x9bb68a)
    }
    /// Failed or removed (terracotta).
    pub fn danger() -> Hsla {
        hex(0xd68a78)
    }
    pub fn diff_added_bg() -> Hsla {
        hexa(0x9bb68a1c)
    }
    pub fn diff_removed_bg() -> Hsla {
        hexa(0xd68a781c)
    }
    /// A highlighted line, such as a search hit.
    pub fn accent_soft() -> Hsla {
        hexa(0xd9a07f24)
    }
    /// Dims the window behind the palette.
    pub fn scrim() -> Hsla {
        hexa(0x0c0b0a99)
    }
}

pub fn init(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let theme = Theme::global_mut(cx);
    let colors = &mut theme.colors;

    colors.background = palette::base();
    colors.foreground = palette::text();
    colors.muted = palette::panel_raised();
    colors.muted_foreground = palette::muted();
    colors.border = palette::hairline();
    colors.input = hexa(0xffeed61f);
    colors.ring = hexa(0xd9a07f66);
    colors.selection = hexa(0xd9a07f40);
    colors.caret = palette::accent();

    colors.sidebar = palette::panel();
    colors.sidebar_foreground = palette::text();
    colors.sidebar_border = palette::hairline();
    colors.sidebar_accent = palette::selected();
    colors.sidebar_accent_foreground = palette::text();

    colors.title_bar = palette::panel();
    colors.title_bar_border = palette::hairline();

    colors.popover = palette::panel_raised();
    colors.popover_foreground = palette::text();
    colors.accent = palette::hover();
    colors.accent_foreground = palette::text();
    colors.list_hover = palette::hover();
    colors.list_active = palette::selected();

    colors.link = palette::accent();
    colors.link_hover = hex(0xe6b596);
    colors.link_active = hex(0xe6b596);

    // A soft sand primary instead of stark white.
    colors.primary = hex(0xd9cfbf);
    colors.primary_foreground = palette::base();
    colors.primary_hover = hex(0xe4dbcd);
    colors.primary_active = hex(0xcfc4b2);
    colors.button_primary = colors.primary;
    colors.button_primary_foreground = colors.primary_foreground;
    colors.button_primary_hover = colors.primary_hover;
    colors.button_primary_active = colors.primary_active;
    colors.secondary = palette::panel_raised();
    colors.secondary_foreground = palette::text();
    colors.secondary_hover = palette::hover();
    colors.secondary_active = palette::selected();

    colors.info = palette::running();
    colors.success = palette::success();
    colors.warning = palette::attention();
    colors.danger = palette::danger();

    // Menlo ships with every macOS (SF Mono only inside Terminal.app).
    theme.mono_font_family = if cfg!(target_os = "macos") {
        "Menlo".into()
    } else if cfg!(target_os = "windows") {
        "Consolas".into()
    } else {
        "DejaVu Sans Mono".into()
    };

    // Components such as buttons read resolved tokens, not `colors`; rebuild
    // them from the palette above.
    theme.tokens = ThemeTokens::from(&theme.colors);
}
