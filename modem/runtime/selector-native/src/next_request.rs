// SPDX-License-Identifier: GPL-2.0-or-later
//! Explicit user intent. No SHA can be inferred from package versions.
use super::{Offline, Profile, bundle, compatible};
use crate::{Choice, Result, require};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fallback {
    Refuse,
    Boot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source<'a> {
    Boot,
    Package {
        version: &'a str,
        manifest: &'a str,
        fallback: Fallback,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request<'a> {
    pub source: Source<'a>,
    pub profile: Profile,
    pub mm: Option<&'a str>,
    pub ofono: Option<&'a str>,
}

impl Offline<'_> {
    /// Encode exact sorted ASCII JSON and a single LF. Neither optional
    /// component can implicitly enable the pair. All native targets refuse
    /// fallback. A cold SAFE return is a separate explicit BOOT request.
    pub fn preference(&self, request: Request<'_>) -> Result<Vec<u8>> {
        let Request {
            source,
            profile,
            mm,
            ofono,
        } = request;
        let manager = matches!(profile, Profile::Manager | Profile::Pair);
        let adapter = matches!(profile, Profile::Adapter | Profile::Pair);
        let enabled = matches!(
            profile,
            Profile::PythonBoth | Profile::Pair | Profile::Adapter
        );
        require(
            manager == mm.is_some() && adapter == ofono.is_some(),
            "wrong-components",
        )?;
        let mut fields = Vec::with_capacity(10);
        let provider = match source {
            Source::Boot => {
                compatible(self.boot, mm, ofono)?;
                "boot"
            }
            Source::Package {
                version,
                manifest,
                fallback,
            } => {
                let item = bundle(manifest)?;
                require(item.version == version, "wrong-version")?;
                compatible(item, mm, ofono)?;
                let action = match fallback {
                    Fallback::Refuse => "refuse",
                    Fallback::Boot if !manager && !adapter => "boot",
                    _ => return Err("native-fallback"),
                };
                fields.push(format!(r#""fallback":"{action}""#));
                fields.push(format!(r#""manifest_sha256":"{manifest}""#));
                "package"
            }
        };
        if let Some(pin) = mm {
            fields.push(String::from(r#""mm_data_native":true"#));
            fields.push(String::from(r#""mm_inbox_native":true"#));
            fields.push(format!(r#""mm_native_sha256":"{pin}""#));
        }
        if profile == Profile::Pair {
            fields.push(String::from(r#""mm_ofono_pair":true"#));
        }
        fields.push(String::from(r#""mode":"standalone""#));
        fields.push(format!(r#""ofono":{enabled}"#));
        if let Some(pin) = ofono {
            fields.push(format!(r#""ofono_native_sha256":"{pin}""#));
        }
        fields.push(format!(r#""source":"{provider}""#));
        let raw = format!("{{{}}}\n", fields.join(",")).into_bytes();
        let checked = Choice::parse(&raw)?;
        require(Profile::from_choice(&checked) == profile, "profile-changed")?;
        Ok(raw)
    }
}
