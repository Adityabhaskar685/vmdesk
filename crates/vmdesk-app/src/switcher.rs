//! "Go to": type part of a name to jump to a machine, or straight into a tmux session, repo
//! or container on any of them.

use std::collections::HashMap;

use gpui::{Context, Div, Entity, Subscription, div, prelude::*, px, rgb};
use vmdesk_core::{Vm, VmId};
use vmdesk_proto::Snapshot;

use crate::field::TextField;
use crate::icon::{Icon, icon};
use crate::kit::{backdrop, label, popover};
use crate::launch::Launch;
use crate::theme::{palette, radius, space, text};
use crate::ui::AppView;

/// How many matches show. Typing more narrows them.
const SHOWN: usize = 10;

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// `None` is this computer.
    pub vm: Option<VmId>,
    pub name: String,
    /// What it is, and on which machine.
    pub about: String,
    /// What to open there; `None` shows the machine itself.
    pub launch: Option<Launch>,
}

pub struct Switcher {
    pub field: Entity<TextField>,
    targets: Vec<Target>,
    pub matches: Vec<Target>,
    pub at: usize,
    _edits: Subscription,
}

impl Switcher {
    pub fn new(vms: &[Vm], cx: &mut Context<AppView>) -> Self {
        let field =
            cx.new(|cx| TextField::new("Machine, tmux session, repo or container", false, cx));
        let edits = cx.observe(&field, |this, field, cx| {
            let query = field.read(cx).text().to_owned();
            if let Some(s) = this.switcher.as_mut() {
                s.matches = matching(&s.targets, &query);
                s.at = 0;
            }
            cx.notify();
        });
        let targets = targets(vms, &HashMap::new());
        Self {
            field,
            matches: matching(&targets, ""),
            targets,
            at: 0,
            _edits: edits,
        }
    }

    /// Adds what the machines' latest snapshots hold, once they are read.
    pub fn found(&mut self, vms: &[Vm], snapshots: &HashMap<VmId, Snapshot>, query: &str) {
        let chosen = self.matches.get(self.at).cloned();
        self.targets = targets(vms, snapshots);
        self.matches = matching(&self.targets, query);
        self.at = chosen
            .and_then(|c| self.matches.iter().position(|t| *t == c))
            .unwrap_or(0);
    }

    pub fn step(&mut self, up: bool) {
        let n = self.matches.len();
        if n > 0 {
            self.at = (self.at + if up { n - 1 } else { 1 }) % n;
        }
    }
}

/// Everything there is to go to: the machines, then their tmux sessions, repos and running
/// containers.
fn targets(vms: &[Vm], snapshots: &HashMap<VmId, Snapshot>) -> Vec<Target> {
    let mut all = vec![Target {
        vm: None,
        name: "This computer".to_owned(),
        about: "local shell".to_owned(),
        launch: None,
    }];
    all.extend(vms.iter().map(|vm| Target {
        vm: Some(vm.id),
        name: vm.name.clone(),
        about: "machine".to_owned(),
        launch: None,
    }));
    let each = || {
        vms.iter()
            .filter_map(|vm| Some((vm, snapshots.get(&vm.id)?)))
    };
    let on = |vm: &Vm, kind: &str, name: &str, launch: Launch| Target {
        vm: Some(vm.id),
        name: name.to_owned(),
        about: format!("{kind} on {}", vm.name),
        launch: Some(launch),
    };
    for (vm, s) in each() {
        all.extend(
            s.tmux
                .iter()
                .map(|t| on(vm, "tmux", &t.name, Launch::Tmux(t.name.clone()))),
        );
    }
    for (vm, s) in each() {
        all.extend(
            s.repos
                .iter()
                .map(|r| on(vm, "repo", &r.path, Launch::Dir(r.path.clone()))),
        );
    }
    for (vm, s) in each() {
        let running = s.containers.iter().filter(|c| c.state == "running");
        all.extend(
            running.map(|c| on(vm, "container", &c.name, Launch::Container(c.name.clone()))),
        );
    }
    all
}

/// The targets with every word of `query` in them, those whose name starts with it first.
fn matching(targets: &[Target], query: &str) -> Vec<Target> {
    let query = query.trim().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found: Vec<(bool, &Target)> = targets
        .iter()
        .filter_map(|t| {
            let name = t.name.to_lowercase();
            let about = t.about.to_lowercase();
            words
                .iter()
                .all(|w| name.contains(w) || about.contains(w))
                .then(|| {
                    let last = name.rsplit('/').next().unwrap_or_default();
                    (!last.starts_with(&query), t)
                })
        })
        .collect();
    found.sort_by_key(|(later, _)| *later);
    found
        .into_iter()
        .take(SHOWN)
        .map(|(_, t)| t.clone())
        .collect()
}

pub fn render(s: &Switcher, cx: &mut Context<AppView>) -> Div {
    let rows = s.matches.iter().enumerate().map(|(i, t)| {
        let target = t.clone();
        let selector = format!("go-to: {}", t.name);
        let glyph = match t.launch {
            Some(_) => Icon::Terminal,
            None => Icon::Expand,
        };
        div()
            .id(("go-to", i))
            .debug_selector(move || selector)
            .h(px(34.))
            .px(space::S)
            .flex()
            .items_center()
            .gap(space::S)
            .rounded(radius::M)
            .cursor_pointer()
            .when(i == s.at, |d| d.bg(rgb(palette().hover)))
            .hover(|s| s.bg(rgb(palette().hover)))
            .child(icon(glyph, px(13.), palette().text_muted))
            .child(div().flex_1().min_w_0().truncate().child(t.name.clone()))
            .child(label(t.about.clone()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.go_to(target.clone(), window, cx);
            }))
    });
    let panel = div()
        .debug_selector(|| "switcher".to_owned())
        .w(px(600.))
        .max_w_full()
        .p(space::S)
        .flex()
        .flex_col()
        .gap(px(2.))
        .rounded(radius::L)
        .border_1()
        .border_color(rgb(palette().border_strong))
        .bg(rgb(palette().elevated))
        .shadow_lg()
        .occlude()
        .text_size(text::BODY)
        .child(div().pb(space::XS).child(s.field.clone()))
        .children(rows)
        .when(s.matches.is_empty(), |d| {
            d.child(div().p(space::M).child(label("Nothing by that name")))
        })
        .child(
            div()
                .px(space::S)
                .pt(space::XS)
                .child(label("↑ ↓ to choose · Enter to open · Esc to close")),
        );
    // The layers inside are placed against this, so it has to cover the window.
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .child(backdrop(
            "switcher-backdrop",
            cx.listener(|this, _, window, cx| this.close_switcher(window, cx)),
        ))
        .child(popover(
            div()
                .absolute()
                .top(px(72.))
                .left_0()
                .w_full()
                .px(space::XL)
                .flex()
                .justify_center()
                .child(panel),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str, about: &str) -> Target {
        Target {
            vm: None,
            name: name.into(),
            about: about.into(),
            launch: None,
        }
    }

    #[test]
    fn every_word_must_match_and_names_that_start_with_it_lead() {
        let all = [
            target("dev93", "machine"),
            target("old-fcci", "tmux on dev93"),
            target("fcci-api", "tmux on dev93"),
            target("/root/fcci", "repo on dev201"),
        ];
        let names = |q: &str| {
            matching(&all, q)
                .into_iter()
                .map(|t| t.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("FCCI"), ["fcci-api", "/root/fcci", "old-fcci"]);
        assert_eq!(names("fcci 201"), ["/root/fcci"]);
        assert_eq!(names("nothing"), Vec::<String>::new());
        assert_eq!(names("").len(), 4);
    }
}
