//! Resolved workspace-memory host state and its live-reconfiguration builder.

use super::*;

#[derive(Debug)]
pub(super) struct WorkspaceMemoryHostState {
    pub(super) service: Option<Arc<WorkspaceMemory>>,
    pub(super) roots: Option<Arc<WorkspaceRootSet>>,
    pub(super) primary: Option<WorkspaceIdentity>,
    pub(super) availability: WorkspaceMemoryAvailability,
    pub(super) trusted_root_count: usize,
    pub(super) quotas: WorkspaceMemoryQuotas,
}

impl WorkspaceMemoryHostState {
    pub(super) fn build(config: &WorkspaceMemoryHostConfig) -> Self {
        if !config.enabled {
            return Self::disabled(config);
        }
        let roots = match WorkspaceRootSet::new(&config.trusted_roots) {
            Ok(roots) if !roots.is_empty() => Arc::new(roots),
            _ => return Self::unavailable(config),
        };
        // WorkspaceRootSet is sorted and deduplicated by canonical identity.
        let primary = roots.roots().first().cloned();
        let memory_config = MemoryConfig {
            enabled: true,
            quotas: (&config.quotas).into(),
            busy_timeout: config.busy_timeout,
            retention: config.retention.clone(),
        };
        let service = match &config.database_path {
            Some(path) => WorkspaceMemory::at_path(path, memory_config),
            None => WorkspaceMemory::new(memory_config),
        };
        match (service, primary) {
            (Ok(service), Some(primary)) => {
                let now = Utc::now();
                if roots.roots().iter().any(|root| {
                    service.prune_retained(root, now, MutationApproval::Approved).is_err()
                }) {
                    return Self::unavailable(config);
                }
                Self {
                    service: Some(Arc::new(service)),
                    roots: Some(roots),
                    primary: Some(primary),
                    availability: WorkspaceMemoryAvailability::Available,
                    trusted_root_count: config.trusted_roots.len(),
                    quotas: config.quotas.clone(),
                }
            }
            _ => Self::unavailable(config),
        }
    }

    fn disabled(config: &WorkspaceMemoryHostConfig) -> Self {
        Self {
            service: None,
            roots: None,
            primary: None,
            availability: WorkspaceMemoryAvailability::Disabled,
            trusted_root_count: config.trusted_roots.len(),
            quotas: config.quotas.clone(),
        }
    }

    fn unavailable(config: &WorkspaceMemoryHostConfig) -> Self {
        Self {
            service: None,
            roots: None,
            primary: None,
            availability: WorkspaceMemoryAvailability::Unavailable,
            trusted_root_count: config.trusted_roots.len(),
            quotas: config.quotas.clone(),
        }
    }
}
