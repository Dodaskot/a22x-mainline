// SPDX-License-Identifier: GPL-2.0-or-later
//! An environment generator of the systemd user manager. The session bus
//! looks for services in XDG_DATA_DIRS in order, so BOOT's directory in front
//! makes its call audio service the one that is started.
pub const GENERATOR: &str = "70-a22x-data-dirs";
const OURS: &str = "/run/a22x/share";
const DEFAULT: &str = "/usr/local/share:/usr/share";

pub fn environment(current: Option<String>) -> String {
    let dirs = current.filter(|s| !s.is_empty()).unwrap_or(DEFAULT.into());
    let rest: Vec<_> = dirs.split(':').filter(|d| *d != OURS).collect();
    format!("XDG_DATA_DIRS={OURS}:{}", rest.join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_directory_comes_first_once_and_the_others_stay() {
        let all = "XDG_DATA_DIRS=/run/a22x/share:/usr/local/share:/usr/share";
        assert_eq!(environment(None), all);
        assert_eq!(environment(Some(String::new())), all);
        assert_eq!(environment(Some("/usr/local/share:/usr/share".into())), all);
        assert_eq!(environment(Some(all[14..].into())), all);
        assert_eq!(
            environment(Some("/var/lib/flatpak/exports/share:/usr/share".into())),
            "XDG_DATA_DIRS=/run/a22x/share:/var/lib/flatpak/exports/share:/usr/share"
        );
    }
}
