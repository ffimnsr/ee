//! Plugin manager lifecycle: stop, restart, reload, and rollback.

use super::*;

impl PluginManager {
    /// Remove one running plugin, disposing its contributions and services.
    fn stop_running_plugin(&mut self, name: &str) -> bool {
        let Some(index) = self.running.iter().position(|plugin| plugin.manifest.name == name)
        else {
            return false;
        };
        let mut plugin = self.running.remove(index);
        for disposer in plugin.contribution_disposers.drain(..).rev() {
            disposer.dispose();
        }
        let provided = std::mem::take(&mut plugin.provided);
        drop(plugin);
        if let Ok(mut registry) = self.services.write() {
            for id in &provided {
                registry.remove(id);
            }
        }
        if let Some(health) = self.health.get_mut(name) {
            health.mark_disabled(HealthReason::Stopped);
        }
        true
    }

    /// Stop every running plugin in reverse activation order.
    pub fn stop(&mut self) {
        let names = self
            .running
            .iter()
            .rev()
            .map(|plugin| plugin.manifest.name.clone())
            .collect::<Vec<_>>();
        for name in names {
            self.stop_running_plugin(&name);
        }
        self.deferred.clear();
        self.activating.clear();
        self.pending_events.clear();
    }

    /// Stop one plugin and keep it stopped across event/language activations.
    pub fn stop_plugin(&mut self, name: &str) -> Result<(), PluginError> {
        if !self.manifests.contains_key(name) {
            return Err(PluginError::Runtime { message: format!("unknown plugin `{name}`") });
        }
        self.stopped.insert(name.to_owned());
        self.deferred.remove(name);
        self.activating.remove(name);
        self.pending_events.remove(name);
        if self.stop_running_plugin(name) {
            self.generation = self.generation.saturating_add(1);
        }
        self.health
            .entry(name.to_owned())
            .or_insert_with(|| HealthTracker::new(self.config.policy))
            .mark_disabled(HealthReason::Stopped);
        Ok(())
    }

    /// Restart one plugin, reactivating it when it was stopped.
    pub fn restart_plugin(&mut self, name: &str) -> Result<(), PluginError> {
        if !self.manifests.contains_key(name) {
            return Err(PluginError::Runtime { message: format!("unknown plugin `{name}`") });
        }
        self.stopped.remove(name);
        if self.running.iter().any(|plugin| plugin.manifest.name == name) {
            return self.reload(name);
        }
        self.activate(name)
    }

    /// Reload one plugin. A failed candidate keeps the old instance live.
    pub fn reload(&mut self, name: &str) -> Result<(), PluginError> {
        let Some(index) = self.running.iter().position(|plugin| plugin.manifest.name == name)
        else {
            return self.activate(name);
        };

        let old_manifest = self.running[index].manifest.clone();
        let provided = self.running[index].provided.clone();

        // Temporarily release provided services so the candidate can register.
        let mut stash: Vec<(ServiceId, Arc<dyn Any + Send + Sync>)> = Vec::new();
        if let Ok(mut registry) = self.services.write() {
            for id in &provided {
                if let Some(service) = registry.remove(id) {
                    stash.push((id.clone(), service));
                }
            }
        }

        let old_disposers = std::mem::take(&mut self.running[index].contribution_disposers);
        for disposer in old_disposers.iter().rev() {
            disposer.dispose();
        }
        drop(old_disposers);

        match self.build_plugin(&old_manifest) {
            Ok(mut candidate) => {
                if old_manifest.kind == PluginKind::Builtin {
                    let missing = candidate
                        .provided
                        .iter()
                        .filter(|id| {
                            self.services
                                .read()
                                .map(|registry| !registry.contains(id))
                                .unwrap_or(true)
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    if !missing.is_empty() {
                        let error = PluginError::Dependency {
                            message: format!(
                                "plugin `{name}` did not register advertised services: {}",
                                missing
                                    .iter()
                                    .map(ToString::to_string)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        };
                        for disposer in candidate.contribution_disposers.drain(..).rev() {
                            disposer.dispose();
                        }
                        drop(candidate);
                        self.rollback_reload(name, index, &old_manifest, stash, &error)?;
                        return Err(error);
                    }
                }

                for disposer in candidate.contribution_disposers.drain(..) {
                    self.running[index].contribution_disposers.push(disposer);
                }
                let old = std::mem::replace(&mut self.running[index], candidate);
                drop(old);
                drop(stash);
                if let Some(health) = self.health.get_mut(name) {
                    health.mark_reloaded();
                }
                self.generation = self.generation.saturating_add(1);
                Ok(())
            }
            Err(error) => {
                self.rollback_reload(name, index, &old_manifest, stash, &error)?;
                Err(error)
            }
        }
    }

    fn rollback_reload(
        &mut self,
        name: &str,
        index: usize,
        old_manifest: &ManifestV2,
        stash: Vec<(ServiceId, Arc<dyn Any + Send + Sync>)>,
        error: &PluginError,
    ) -> Result<(), PluginError> {
        // Remove any services the failed candidate may have registered.
        if let Ok(mut registry) = self.services.write() {
            for raw in &old_manifest.provides.services {
                if let Ok(id) = raw.parse::<ServiceId>() {
                    registry.remove(&id);
                }
            }
            for (id, service) in stash {
                let _ = registry.register_erased(id, service);
            }
        }

        let mut restored = Vec::new();
        for contribution in collect_manifest_contributions(old_manifest) {
            if let Ok(disposer) = self.contributions.contribute(contribution) {
                restored.push(disposer);
            }
        }
        self.running[index].contribution_disposers = restored;

        let diagnostic = Diagnostic::from_plugin_error(
            error,
            DiagnosticPhase::Activation,
            name.to_owned(),
            self.origins.get(name).map(|origin| origin.manifest_path.clone()),
        );
        self.diagnostics.push(diagnostic);
        if let Some(health) = self.health.get_mut(name) {
            health.mark_degraded(HealthReason::ApplyFailed);
        }
        Ok(())
    }
}
