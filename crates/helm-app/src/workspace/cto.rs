//! The CTO's page in the window.

use super::*;
use crate::cto::{Cto, CtoGlobal};
use crate::cto_view::CtoView;

/// Makes the CTO. It does nothing until the human asks it to.
pub(super) fn start(cx: &mut Context<Workspace>) -> (Entity<Cto>, Subscription) {
    let cto = cx.new(|_| Cto::new());
    cx.set_global(CtoGlobal(cto.clone()));
    let watch = cx.observe(&cto, |_, _, cx| cx.notify());
    (cto, watch)
}

impl Workspace {
    pub(super) fn open_cto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cto = self.cto.clone();
        let view = self
            .cto_view
            .get_or_insert_with(|| cx.new(|cx| CtoView::new(cto, window, cx)))
            .clone();
        view.update(cx, |view, cx| view.opened(cx));
        self.settings = None;
        self.arch_full = false;
        self.page = Some(Page::Cto);
        // The message box is out of sight, so Esc comes here.
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Does things on the CTO's page (development builds only): see
    /// `HELM_DEV_CTO` in dev.rs.
    #[cfg(feature = "dev-tools")]
    pub fn dev_cto(&mut self, op: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Some(Page::Cto) {
            self.open_cto(window, cx);
        }
        let (op, rest) = op.split_once(':').unwrap_or((op, ""));
        let cto = self.cto.clone();
        match op {
            "open" => {}
            "start" => cto.update(cx, |cto, cx| cto.start(cx)),
            "agent" => cto.update(cx, |cto, cx| {
                let (harness, model) = rest.split_once('=').unwrap_or((rest, ""));
                let model = Some(model.to_string()).filter(|model| !model.is_empty());
                cto.choose_agent(harness, model, None, cx)
            }),
            "exclude" | "include" => {
                let folder = cto
                    .read(cx)
                    .sources()
                    .into_iter()
                    .find(|source| source.name == rest)
                    .map(|source| source.folder);
                if let Some(folder) = folder {
                    cto.update(cx, |cto, cx| cto.include(&folder, op == "include", cx));
                }
            }
            "pause" => cto.update(cx, |cto, cx| cto.pause("Paused.", cx)),
            "resume" => cto.update(cx, |cto, cx| cto.resume(cx)),
            "forget" => cto.update(cx, |cto, cx| cto.forget(cx)),
            "work" => cto.update(cx, |cto, cx| cto.set_at_work(rest != "off", cx)),
            "again" => cto.update(cx, |cto, cx| cto.check_again(cx)),
            "decided" => {
                for ruled in cto.read(cx).rulings() {
                    println!(
                        "helm-dev: ruling {} T{} {}: {}{}",
                        ruled.id,
                        ruled.issue,
                        ruled.matter.label(),
                        ruled.outcome(),
                        match &ruled.overruled {
                            Some(overruled) => format!(", changed to {}", overruled.to),
                            None => String::new(),
                        }
                    );
                }
            }
            "clearlog" => cto.update(cx, |cto, cx| cto.clear_log(cx)),
            "log" => {
                if let Some(store) = AppState::global(cx).store() {
                    store.flush();
                    for (id, entry) in store.decision_log().unwrap_or_default() {
                        let entry = serde_json::to_string(&entry).unwrap_or_default();
                        println!("helm-dev: log {id} {entry}");
                    }
                    let quotes = store.log_quotes().unwrap_or_default().len();
                    println!("helm-dev: log has {quotes} quotes");
                }
            }
            "stage" => {
                let cto = cto.read(cx);
                println!(
                    "helm-dev: cto {:?}, {} projects, {:?} runs and tries, {} records, {:?}, \
                     paused {:?}",
                    cto.stage(),
                    cto.sources().len(),
                    cto.plan(),
                    cto.known().len(),
                    cto.score(),
                    cto.settings.paused
                );
            }
            _ => {
                if let Some(view) = &self.cto_view {
                    view.update(cx, |view, cx| view.dev(op, rest, window, cx));
                }
            }
        }
    }
}
