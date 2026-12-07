//! Offering receivers: the programs that have a manifest, the programs in
//! the native registry, the programs that have live instances and the
//! targets of live instances, for a list of content items.

use std::collections::BTreeSet;
use std::os::fd::OwnedFd;

use bytes::Bytes;
use opcp_core::offer::{accepts_all, program_ranges, route};
use opcp_core::{Content, Destination, Passable, Platform, Program, ProgramId, Route};

use super::Desktop;
use super::entry::DesktopEntry;
use super::{dirs, launch, manifest, program};

/// What kind of receiver is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverKind {
    Program,
    Target,
}

/// A receiver that may be offered for some content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The destination to deliver to: the program, or the instance, through
    /// the endpoint by which it was listed, and the target.
    pub destination: Destination,
    /// The name to display. For a target, untrusted text.
    pub name: String,
    pub kind: ReceiverKind,
    /// How the content would reach it.
    pub route: Route,
}

/// What to look for when offering receivers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OfferOptions {
    /// Ask the live instances for their targets.
    pub targets: bool,
    /// The sender saves content to a file when that is what it takes to
    /// launch a program through the native registry with it.
    pub save: bool,
}

impl Desktop {
    /// The programs that have live instances: the entries of `<opcp>` whose
    /// names are program identifiers and that have instance entries, sorted.
    /// Whether an instance is live is learned by opening a channel to it.
    pub fn programs_with_instances(&self) -> BTreeSet<String> {
        let Ok(dir) = dirs::opcp(&self.env, false) else {
            return BTreeSet::new();
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return BTreeSet::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| program::is_valid(n))
            .filter(|n| {
                !self
                    .instances(&ProgramId::new(n.as_str()).expect("valid"))
                    .is_empty()
            })
            .collect()
    }

    /// Whether some instance of `program` accepts a channel from this
    /// sender and is that program.
    pub async fn is_live(&self, program: &ProgramId) -> bool {
        for i in self.instances(program) {
            if let Some(o) = self.open(program, &i).await {
                if o.user_known && matches!(&o.program, Program::Known(p) if p == program) {
                    return true;
                }
            }
        }
        false
    }

    /// The receivers that may be offered for `content`: every program whose
    /// media ranges match every item, among those that have a manifest, are
    /// in the native registry or have live instances; and, with
    /// `options.targets`, every target of their live instances whose
    /// `accepts` matches every item. A program without a manifest and
    /// without live instances is offered only when the content can be passed
    /// to it through the native registry, directly or, with `options.save`,
    /// after saving it to a file; one with a manifest and without live
    /// instances, only when it can be launched. Programs come first, sorted
    /// by name, then targets.
    pub async fn receivers(
        &self,
        content: &[Content<Bytes, OwnedFd>],
        options: OfferOptions,
    ) -> Vec<Offer> {
        let hierarchy = self.hierarchy();
        let live = self.programs_with_instances();
        let mut ids: BTreeSet<String> = manifest::ids(&self.env);
        ids.extend(
            DesktopEntry::ids(&self.env)
                .into_iter()
                .filter(|i| program::is_valid(i)),
        );
        ids.extend(live.iter().cloned());

        let mut programs = Vec::new();
        // For each offer, the entry through which it would be launched, when
        // it has no manifest and no live instances.
        let mut launched: Vec<Option<DesktopEntry>> = Vec::new();
        let mut live_ids = Vec::new();
        for id in ids {
            let id = ProgramId::new(id).expect("valid");
            let manifest = self.manifest(&id);
            let entry = self.entry(&id);
            let registry = entry.as_ref().map(|e| e.ranges());
            let ranges = program_ranges(
                manifest.as_ref().map(|m| &m.accepts[..]),
                registry.as_deref(),
            );
            let is_live = live.contains(id.as_str()) && self.is_live(&id).await;
            if is_live {
                live_ids.push(id.clone());
            }
            if !accepts_all(ranges, content, hierarchy) {
                continue;
            }
            // A program with a manifest that cannot be launched is reached
            // only while it is live.
            if !is_live
                && manifest.is_some()
                && !entry
                    .as_ref()
                    .is_some_and(launch::launchable_without_content)
            {
                continue;
            }
            let passable = match (&manifest, &entry) {
                (None, Some(e)) if !is_live => {
                    launch::passable(&self.env, e, content, hierarchy, options.save)
                }
                _ => Passable::No,
            };
            let Some(route) = route(manifest.is_some(), is_live, passable) else {
                continue;
            };
            launched.push(match route {
                Route::Opcp => None,
                _ => entry,
            });
            programs.push(Offer {
                name: self.display_name(&id),
                destination: Destination::program(id),
                kind: ReceiverKind::Program,
                route,
            });
        }
        let mut programs = self.one_per_program(programs, launched);
        programs.sort_by_key(|o| {
            (
                o.name.to_lowercase(),
                o.destination.program.as_str().to_owned(),
            )
        });

        let mut targets = Vec::new();
        if options.targets {
            // Every instance at once, each for at most `targets_wait`: one
            // that is slow does not delay the others. Stopping waiting
            // closes its channel.
            let lists = futures_util::future::join_all(live_ids.into_iter().map(|id| async move {
                let to = Destination::program(id.clone());
                let found = tokio::time::timeout(self.targets_wait, self.targets(&to, false)).await;
                (id, found)
            }))
            .await;
            for (id, found) in lists {
                let Ok(Ok((reached, list))) = found else {
                    continue;
                };
                let mut found: Vec<Offer> = list
                    .into_iter()
                    .filter(|t| t.may_be_offered(content, hierarchy))
                    .map(|t| Offer {
                        destination: reached.destination(id.clone()).with_target(t.id),
                        name: t.name,
                        kind: ReceiverKind::Target,
                        route: Route::Opcp,
                    })
                    .collect();
                found.sort_by_key(|o| o.name.to_lowercase());
                targets.extend(found);
            }
        }
        programs.extend(targets);
        programs
    }

    /// Offers as one the programs launched through entries with the same
    /// localized `Name` and `Exec`, compared byte by byte, and the same
    /// value of `DBusActivatable`, `false` when absent: the first, in byte order of desktop file ID, among those
    /// without `NoDisplay=true`, or among all of them when every one has
    /// it. `offers` are in byte order of identifier.
    fn one_per_program(
        &self,
        offers: Vec<Offer>,
        launched: Vec<Option<DesktopEntry>>,
    ) -> Vec<Offer> {
        type Key = (Option<String>, Option<String>, bool);
        let locale = self.env.locale.as_deref();
        let key = |e: &DesktopEntry| -> Key {
            (
                e.name(locale),
                e.raw_value("Exec").map(String::from),
                e.dbus_activatable(),
            )
        };
        // The index of the offer kept for each key.
        let mut kept: Vec<(Key, usize, bool)> = Vec::new();
        for (i, e) in launched.iter().enumerate() {
            let Some(e) = e else { continue };
            let (k, shown) = (key(e), !e.no_display());
            match kept.iter_mut().find(|(kk, _, _)| *kk == k) {
                Some(slot) if shown && !slot.2 => *slot = (k, i, true),
                Some(_) => {}
                None => kept.push((k, i, shown)),
            }
        }
        offers
            .into_iter()
            .zip(launched)
            .enumerate()
            .filter(|(i, (_, e))| match e {
                None => true,
                Some(e) => kept.iter().any(|(k, j, _)| *k == key(e) && j == i),
            })
            .map(|(_, (o, _))| o)
            .collect()
    }
}
