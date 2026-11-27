//! Embedded assets: the kit's default component icons plus the extra Lucide
//! icons Helm uses.

use std::borrow::Cow;

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    pub ExtraIcons,
    [
        Blocks,
        Brain,
        Circle,
        CircleDashed,
        CircleDot,
        CircleStop,
        Clock,
        Download,
        FilePen,
        FileSearch,
        FolderPlus,
        GitBranch,
        GitMerge,
        Hammer,
        ListChecks,
        MessageSquare,
        MessageSquarePlus,
        MessagesSquare,
        Move,
        Package,
        Pencil,
        Send,
        ShieldAlert,
        ShieldCheck,
        Sparkles,
        SquarePen,
        Terminal,
        TextSearch,
        UsersRound,
        Wrench,
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
