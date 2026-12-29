//! Settings of the editor that choose what is shown. The severity of the lints is in `config.rs`.

use std::collections::BTreeSet;

use serde_json::Value;

/// Hints at the same position are shown in this order
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HintKind {
    /// Value of the variables that never change
    Constants,
    Sliders,
    Pins,
    MagicNumbers,
    ParameterNames,
    BlockEnds,
}

impl HintKind {
    const ALL: [Self; 6] = [
        Self::Constants,
        Self::Sliders,
        Self::Pins,
        Self::MagicNumbers,
        Self::ParameterNames,
        Self::BlockEnds,
    ];

    /// Name of the setting
    const fn name(self) -> &'static str {
        match self {
            Self::Constants => "constants",
            Self::Sliders => "sliders",
            Self::Pins => "pins",
            Self::MagicNumbers => "magicNumbers",
            Self::ParameterNames => "parameterNames",
            Self::BlockEnds => "blockEnds",
        }
    }

    const fn is_enabled_by_default(self) -> bool {
        !matches!(self, Self::Constants)
    }
}

/// Which inlay hints are shown
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintSettings {
    disabled: BTreeSet<HintKind>,
}

impl Default for HintSettings {
    fn default() -> Self {
        Self::new(None)
    }
}

impl HintSettings {
    /// `settings` is an object with a boolean for each kind
    pub fn new(settings: Option<&Value>) -> Self {
        let mut disabled = BTreeSet::from(HintKind::ALL);
        disabled.retain(|kind| !is_enabled(settings, kind.name(), kind.is_enabled_by_default()));
        Self { disabled }
    }

    #[cfg(test)]
    pub fn all() -> Self {
        Self::only(&HintKind::ALL)
    }

    #[cfg(test)]
    pub fn only(kinds: &[HintKind]) -> Self {
        let mut disabled = BTreeSet::from(HintKind::ALL);
        disabled.retain(|kind| !kinds.contains(kind));
        Self { disabled }
    }

    pub fn is_enabled(&self, kind: HintKind) -> bool {
        !self.disabled.contains(&kind)
    }
}

/// What is shown above the code
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LensSettings {
    /// The number of references of each function
    pub references: bool,
}

impl LensSettings {
    pub fn new(settings: Option<&Value>) -> Self {
        Self {
            references: is_enabled(settings, "references", true),
        }
    }
}

fn is_enabled(settings: Option<&Value>, name: &str, default: bool) -> bool {
    settings
        .and_then(|settings| settings.get(name)?.as_bool())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{HintKind, HintSettings, LensSettings};

    #[test]
    fn default_settings() {
        let default = HintSettings::default();
        assert!(!default.is_enabled(HintKind::Constants));
        assert!(default.is_enabled(HintKind::Pins));
        for settings in [
            json!(null),
            json!([]),
            json!({"pins": 1, "nope": false}),
            json!({"pins": true}),
        ] {
            assert_eq!(HintSettings::new(Some(&settings)), default);
            assert!(LensSettings::new(Some(&settings)).references);
        }
        let settings = HintSettings::new(Some(&json!({"constants": true, "pins": false})));
        assert!(settings.is_enabled(HintKind::Constants));
        assert!(!settings.is_enabled(HintKind::Pins));
        assert!(settings.is_enabled(HintKind::Sliders));
    }

    #[test]
    fn vscode_has_all_the_settings() {
        let manifest = include_str!("../../editors/vscode/package.json");
        let manifest: Value = serde_json::from_str(manifest).unwrap();
        let settings = &manifest["contributes"]["configuration"]["properties"];
        let found = settings.as_object().unwrap().iter().filter(|(name, _)| {
            ["inlayHints", "codeLens"]
                .iter()
                .any(|group| name.starts_with(&format!("jsfx-plus.{group}.")))
        });
        let mut found: Vec<_> = found
            .map(|(name, setting)| (name.clone(), setting["default"].clone()))
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        let mut expected: Vec<_> = HintKind::ALL
            .iter()
            .map(|kind| {
                let name = format!("jsfx-plus.inlayHints.{}", kind.name());
                (name, json!(kind.is_enabled_by_default()))
            })
            .collect();
        expected.push(("jsfx-plus.codeLens.references".to_string(), json!(true)));
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(found, expected);
    }
}
