//! Where a record copied in from another system came from.
//!
//! [`crate::PostOptions::copied`] marks an entry the import path itself
//! posted. The late-recording control leaves that entry out, and its page
//! says it was copied. A hand-entered entry leaves the flag false.
//!
//! A module that posts those entries contributes here, keyed by the owner
//! module it already stores on the entry. Entries it already posted then
//! use its sentence and link, and setup can say that the module loads the
//! chart. The ledger names no such module itself.
use bilibi_module_registry::{Catalog, Consumer, Entry, RegistryError};

use std::sync::OnceLock;

/// The catalog key origins are contributed to.
pub const COPIED_ORIGINS: &str = "finance/ledger.copied_origins";

/// One module's wording for the records it copied in.
///
/// Contribute it as `Contribution::new(COPIED_ORIGINS, "<module id>/copied-origin", provenance, &CopiedOriginDefinition { origin: &ORIGIN })`.
/// `owner_module` is the exact owner stored on those entries. `line` is the
/// sentence on the entry. `href` and `link` are both set, or both empty.
/// When `loads_chart` is set, `chart_line` is added to the chart row on
/// Finance setup and to an empty chart.
pub struct CopiedOrigin {
    pub owner_module: &'static str,
    pub label: &'static str,
    pub line: &'static str,
    pub href: &'static str,
    pub link: &'static str,
    pub loads_chart: bool,
    pub chart_line: &'static str,
}

/// The contribution payload.
pub struct CopiedOriginDefinition {
    pub origin: &'static CopiedOrigin,
}

/// The chart sentence a contribution asked setup to show, with its link
/// when it has one.
#[derive(Clone, Copy)]
pub struct ChartLoadNote {
    pub line: &'static str,
    pub href: &'static str,
    pub link: &'static str,
}

fn module_ok(module: &str) -> bool {
    let Some((container, name)) = module.split_once('/') else {
        return false;
    };
    let part = |text: &str| {
        let mut bytes = text.bytes();
        matches!(bytes.next(), Some(b) if b.is_ascii_lowercase())
            && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    part(container) && part(name)
}

fn link_ok(href: &str, link: &str) -> bool {
    if href.is_empty() && link.is_empty() {
        return true;
    }
    !href.is_empty()
        && !link.trim().is_empty()
        && href.starts_with('/')
        && !href.starts_with("//")
        && !href.chars().any(char::is_whitespace)
        && href.len() <= 200
        && link.len() <= 80
}

fn validate(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    let mut seen = Vec::new();
    for entry in entries {
        let origin = entry.get::<CopiedOriginDefinition>()?.origin;
        if !entry.id.starts_with(entry.provenance.module) {
            return Err(RegistryError::Contribution(format!(
                "invalid copied origin {} at {}:{}",
                entry.id, entry.provenance.source, entry.provenance.line
            )));
        }
        if !module_ok(origin.owner_module)
            || origin.label.trim().is_empty()
            || origin.line.trim().is_empty()
            || !link_ok(origin.href, origin.link)
            || (origin.loads_chart && origin.chart_line.trim().is_empty())
        {
            return Err(RegistryError::Contribution(format!(
                "copied origin {} needs its owner module, label, line and link at {}:{}",
                entry.id, entry.provenance.source, entry.provenance.line
            )));
        }
        if seen.contains(&origin.owner_module) {
            return Err(RegistryError::Contribution(format!(
                "two copied origins name {}",
                origin.owner_module
            )));
        }
        seen.push(origin.owner_module);
    }
    Ok(())
}

inventory::submit! { Consumer::new::<CopiedOriginDefinition>(COPIED_ORIGINS, crate::MODULE, validate) }

static ORIGINS: OnceLock<Vec<&'static CopiedOrigin>> = OnceLock::new();

pub(crate) fn bind() -> bilibi_module_registry::Result<()> {
    let catalog = Catalog::discover(&bilibi_module_registry::discover()?)?;
    let mut origins = Vec::new();
    for entry in catalog.entries::<CopiedOriginDefinition>(COPIED_ORIGINS)? {
        origins.push(entry.get::<CopiedOriginDefinition>()?.origin);
    }
    ORIGINS
        .set(origins)
        .map_err(|_| RegistryError::Service("duplicate ledger copied origins binding".into()))
}

fn origins() -> &'static [&'static CopiedOrigin] {
    ORIGINS.get().map(Vec::as_slice).unwrap_or(&[])
}

/// The contribution for entries owned by `owner_module`, when one is mounted.
pub fn origin_for(owner_module: &str) -> Option<&'static CopiedOrigin> {
    origins()
        .iter()
        .copied()
        .find(|o| o.owner_module == owner_module)
}

/// Chart sentences for modules that load the chart. Empty when none do.
pub fn chart_load_notes() -> Vec<ChartLoadNote> {
    origins()
        .iter()
        .filter(|origin| origin.loads_chart)
        .map(|origin| ChartLoadNote {
            line: origin.chart_line,
            href: origin.href,
            link: origin.link,
        })
        .collect()
}

/// Owner modules whose entries were copied in. Passed to the late-recording
/// queries so a hand-entered entry is never matched by name.
pub(crate) fn owner_modules() -> Vec<String> {
    origins()
        .iter()
        .map(|origin| origin.owner_module.to_owned())
        .collect()
}

/// True only for an entry the import path marked, or one whose owner module
/// contributed an origin. A hand-entered entry is neither.
pub(crate) fn skips_late(copied: bool, owner_module: Option<&str>) -> bool {
    copied || owner_module.is_some_and(|module| origin_for(module).is_some())
}

#[cfg(test)]
mod tests {
    use super::skips_late;

    #[test]
    fn a_hand_entered_entry_is_not_an_import() {
        assert!(!skips_late(false, None));
        assert!(!skips_late(false, Some("finance/payables")));
        assert!(skips_late(true, None));
        assert!(skips_late(true, Some("finance/ledger")));
    }
}
