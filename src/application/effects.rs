//! What an operation leaves to do once the save holding its change is
//! durable, as data. The driver releases it with the writer's proof
//! (`Durable`); nothing here performs it. A dropped value is a build error
//! (`#[must_use]` under `-D warnings`), so every path either releases it or
//! says why it never will.
use super::runs::Queued;
use control_journal::writer::Durable;

/// Work held until durability: the dispatcher wake a queued run needs, and
/// the watch spools whose deletion the save records. The live-update bump
/// stays with the save itself.
#[must_use = "effects run only once released after durability, or are forgone with a reason"]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Effects {
    wake: bool,
    spools: Vec<String>,
    deployments: Vec<(String, crate::inference::DeploySpec)>,
    vault_unlocks: Vec<(String, Option<String>)>,
}

/// Released effects, for the driver to perform.
#[must_use = "released effects are for the driver to perform"]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Released {
    pub(crate) wake: bool,
    /// Watches whose spool files go.
    pub(crate) spools: Vec<String>,
    /// Operator-approved local model deployments to start once durable.
    pub(crate) deployments: Vec<(String, crate::inference::DeploySpec)>,
    /// Operator-approved Standard vault unlocks to trigger off-lock once durable.
    pub(crate) vault_unlocks: Vec<(String, Option<String>)>,
}

impl From<Queued> for Effects {
    fn from(_: Queued) -> Self {
        Self::wake()
    }
}

impl Effects {
    pub(crate) fn none() -> Self {
        Self::default()
    }
    /// The dispatcher wake of an effect plan that queued a run itself and
    /// asks for the wake only after its checkpoint (`WakeDispatcher`).
    pub(crate) fn wake() -> Self {
        Self {
            wake: true,
            spools: Vec::new(),
            deployments: Vec::new(),
            vault_unlocks: Vec::new(),
        }
    }
    /// The spool files of `watches`, whose records the save deletes: they
    /// go only once that deletion is durable.
    pub(crate) fn discard(watches: Vec<String>) -> Self {
        Self {
            wake: false,
            spools: watches,
            deployments: Vec::new(),
            vault_unlocks: Vec::new(),
        }
    }
    /// Starts an operator-approved local model deployment once the grant is durable.
    pub(crate) fn deploy_local_model(chat: String, spec: crate::inference::DeploySpec) -> Self {
        Self {
            wake: false,
            spools: Vec::new(),
            deployments: vec![(chat, spec)],
            vault_unlocks: Vec::new(),
        }
    }
    /// Triggers an operator-approved Standard vault unlock off the state lock once durable.
    pub(crate) fn unlock_vault(chat: String, secret: Option<String>) -> Self {
        Self {
            wake: false,
            spools: Vec::new(),
            deployments: Vec::new(),
            vault_unlocks: vec![(chat, secret)],
        }
    }
    /// Both sets, for an operation that queued several things.
    pub(crate) fn and(self, other: impl Into<Self>) -> Self {
        let other = other.into();
        Self {
            wake: self.wake || other.wake,
            spools: self.spools.into_iter().chain(other.spools).collect(),
            deployments: self.deployments.into_iter().chain(other.deployments).collect(),
            vault_unlocks: self.vault_unlocks.into_iter().chain(other.vault_unlocks).collect(),
        }
    }
    /// The effects, now that the save holding them is durable.
    pub(crate) fn release(self, _: &Durable) -> Released {
        Released {
            wake: self.wake,
            spools: self.spools,
            deployments: self.deployments,
            vault_unlocks: self.vault_unlocks,
        }
    }
    /// For a legacy caller that saves while still holding the state lock:
    /// its change is durable exactly when that save returned `Ok`, and no
    /// one saw it before. Converted callers use [`release`](Self::release).
    pub(crate) fn after_held_save<E>(self, saved: &Result<(), E>) -> Released {
        let held = saved.is_ok();
        Released {
            wake: self.wake && held,
            spools: if held { self.spools } else { Vec::new() },
            deployments: if held { self.deployments } else { Vec::new() },
            vault_unlocks: if held { self.vault_unlocks } else { Vec::new() },
        }
    }
    /// Never released: the change was undone, or is not durable yet and
    /// whoever acts on it later finds it in state (the dispatcher scans the
    /// queue every two seconds; a forgone spool stays on disk, as after a
    /// crash between a save and its discard).
    pub(crate) fn forgo(self) {}
}

/// An operation with nothing to do after durability.
impl From<()> for Effects {
    fn from((): ()) -> Self {
        Self::none()
    }
}
