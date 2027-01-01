//! Embedded assets: the kit's default component icons plus the extra Lucide
//! icons Helm uses.

use std::borrow::Cow;

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    pub ExtraIcons,
    [
        AppWindow,
        Archive,
        ArchiveRestore,
        ArrowRightLeft,
        Blocks,
        Box,
        Brain,
        Circle,
        CircleDashed,
        CircleDot,
        CircleStop,
        Clock,
        Compass,
        Database,
        Download,
        Expand,
        FilePen,
        FilePenLine,
        FileSearch,
        FolderPlus,
        GitBranch,
        GitCompare,
        GitMerge,
        Hammer,
        House,
        ListChecks,
        Lock,
        MessageSquare,
        MessageSquarePlus,
        MessagesSquare,
        Move,
        Package,
        Paperclip,
        Pencil,
        Route,
        Send,
        Server,
        ShieldAlert,
        ShieldCheck,
        Shrink,
        SlidersHorizontal,
        Smartphone,
        Sparkles,
        SquarePen,
        Terminal,
        TextSearch,
        Trash,
        UsersRound,
        Workflow,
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
