//! What a shell can be opened for: to go back to a tmux session, into a container, or to a
//! directory. Each is a command typed into a login shell on the VM, so you see what ran and,
//! when it fails, why.

use vmdesk_collect::work::{Anchor, CurrentWork};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// Attach to the tmux session of this name.
    Tmux(String),
    /// A shell in this directory.
    Dir(String),
    /// A shell inside the container of this name.
    Container(String),
    /// Follow the container's log.
    Logs(String),
}

impl Launch {
    /// Back to what you were doing: the tmux session it runs in, else its repo or directory.
    pub fn resume(work: &CurrentWork) -> Option<Self> {
        let (tmux, cwd) = match work.anchor.as_ref()? {
            Anchor::Process { cwd, .. } => (None, cwd.as_ref()),
            Anchor::Tmux { name, cwd } => (Some(name), cwd.as_ref()),
        };
        if let Some(name) = tmux.or(work.tmux.as_ref()) {
            return Some(Self::Tmux(name.clone()));
        }
        cwd.or(work.repo.as_ref().map(|r| &r.path))
            .map(|dir| Self::Dir(dir.clone()))
    }

    /// The tab's title.
    pub fn title(&self) -> String {
        match self {
            Self::Tmux(name) | Self::Container(name) => name.clone(),
            Self::Logs(name) => format!("{name} logs"),
            Self::Dir(path) => path
                .rsplit('/')
                .find(|part| !part.is_empty())
                .unwrap_or(path)
                .to_owned(),
        }
    }

    /// What to type, with the Enter. The names come from the VM, so they are quoted, and one
    /// with a control character, which the terminal would act on even inside quotes, gives
    /// nothing. The leading space keeps the line out of most shells' history.
    pub fn input(&self) -> Option<Vec<u8>> {
        let (Self::Tmux(name) | Self::Dir(name) | Self::Container(name) | Self::Logs(name)) = self;
        let flag = name.starts_with('-') && !matches!(self, Self::Tmux(_));
        if name.is_empty() || flag || name.chars().any(char::is_control) {
            return None;
        }
        let command = match self {
            // `=` matches the name exactly. Detaching ends the shell, so its pane closes; a
            // failure leaves the pane open to say why.
            Self::Tmux(name) => format!(
                "tmux attach-session -t {} && exit",
                quote(&format!("={name}"))
            ),
            Self::Dir(path) => format!("cd {}", quote(path)),
            Self::Container(name) => format!(
                "docker exec -it {} sh -c 'command -v bash >/dev/null && exec bash || exec sh' && exit",
                quote(name)
            ),
            Self::Logs(name) => format!("docker logs -f --tail 200 {}", quote(name)),
        };
        Some(format!(" {command}\r").into_bytes())
    }
}

/// `text` as one shell word.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(launch: &Launch) -> Option<String> {
        launch.input().map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn names_from_the_vm_stay_one_word() {
        assert_eq!(
            typed(&Launch::Tmux("ci api".into())).unwrap(),
            " tmux attach-session -t '=ci api' && exit\r"
        );
        assert_eq!(
            typed(&Launch::Dir("/srv/it's; reboot".into())).unwrap(),
            " cd '/srv/it'\\''s; reboot'\r"
        );
    }

    #[test]
    fn a_name_the_terminal_would_act_on_is_refused() {
        for name in ["", "a\rreboot", "a\x03", "--privileged"] {
            assert_eq!(typed(&Launch::Container(name.into())), None, "{name:?}");
        }
    }
}
