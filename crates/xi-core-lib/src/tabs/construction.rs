//! `impl CoreState` methods: construction.
use super::*;

impl CoreState {
    pub(crate) fn new(
        peer: &RpcPeer,
        config_dir: Option<PathBuf>,
        extras_dir: Option<PathBuf>,
        workspace_trusted: bool,
        workspace_root: Option<PathBuf>,
        plugin_settings: Value,
    ) -> Self {
        let plugin_settings = match plugin_settings {
            Value::Object(map) => Value::Object(map),
            _ => Value::Object(serde_json::Map::new()),
        };
        #[cfg(feature = "notify")]
        let mut watcher = FileWatcher::new(peer.clone());

        let config_manager = ConfigManager::new(config_dir, extras_dir);
        let workspace_root = workspace_root
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        let plugins_dir = config_manager.get_plugins_dir();
        if let Some(p) = plugins_dir.as_ref() {
            #[cfg(feature = "notify")]
            watcher.watch_filtered(p, true, PLUGIN_EVENT_TOKEN, |p| p.is_dir() || !p.exists());
        }

        CoreState {
            views: BTreeMap::new(),
            editors: BTreeMap::new(),
            #[cfg(feature = "notify")]
            file_manager: FileManager::new(watcher),
            #[cfg(not(feature = "notify"))]
            file_manager: FileManager::new(),
            kill_ring: RefCell::new(Rope::from("")),
            width_cache: RefCell::new(WidthCache::new()),
            config_manager,
            workspace_trusted,
            workspace_root,
            self_ref: None,
            plugin_settings,
            pending_views: Vec::new(),
            pending_line_ending_verifications: Vec::new(),
            peer: Client::new(peer.clone()),
            id_counter: Counter::default(),
            plugin_host: None,
            plugin_notifier: None,
            plugin_generation: 0,
            queued_plugin_controls: Vec::new(),
            queued_plugin_commands: Vec::new(),
            pending_plugin_language_activations: Vec::new(),
        }
    }

    /// Applies a workspace trust change after the first-open decision: the
    /// workspace plugin root is re-discovered, so trusting a workspace does
    /// not require an editor restart and revoking trust unloads its plugins.
    pub(crate) fn set_workspace_trust(&mut self, trusted: bool, workspace_root: Option<PathBuf>) {
        let root_changed = workspace_root.as_ref().is_some_and(|root| root != &self.workspace_root);
        if self.workspace_trusted == trusted && !root_changed {
            return;
        }
        self.workspace_trusted = trusted;
        if let Some(root) = workspace_root {
            self.workspace_root = root;
        }
        self.restart_plugin_host();
    }

    /// Applies merged `[plugins.<name>]` settings to the v2 plugin host. An
    /// unchanged table is a no-op so config reloads do not restart plugins.
    pub(crate) fn set_plugin_settings(&mut self, settings: Table) {
        let next = Value::Object(settings);
        if next == self.plugin_settings {
            return;
        }
        self.plugin_settings = next;
        self.restart_plugin_host();
    }

    fn restart_plugin_host(&mut self) {
        self.plugin_host = None;
        self.plugin_notifier = None;
        self.plugin_host_start();
    }

    pub(super) fn next_view_id(&self) -> ViewId {
        ViewId(self.id_counter.next())
    }

    pub(super) fn next_buffer_id(&self) -> BufferId {
        BufferId(self.id_counter.next())
    }

    pub(crate) fn finish_setup(&mut self, self_ref: WeakXiCore) {
        self.self_ref = Some(self_ref);

        let languages = merged_runtime_languages(&Default::default());
        let languages_ids = languages.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
        self.peer.available_languages(languages_ids);
        let lang_config_changes = self.config_manager.set_languages(languages);
        if let Err(error) = reload_default_runtime_loader_languages(self.config_manager.languages())
        {
            warn!("failed reloading runtime loader language config: {error}");
        }
        self.handle_config_changes(lang_config_changes);

        self.plugin_host_start();
    }

    /// Sets (overwriting) the config for a given domain.
    pub(super) fn set_config(&mut self, domain: ConfigDomain, table: Table) {
        let plugin_name = match &domain {
            ConfigDomain::PluginConfig(name) => Some(name.clone()),
            _ => None,
        };
        match self.config_manager.set_user_config(domain, table.clone()) {
            Err(e) => self.peer.alert(format!("{}", e)),
            Ok(changes) => {
                if let Some(plugin_name) = plugin_name {
                    if let Some(host) = self.plugin_host.as_ref() {
                        let _ = host.emit(&crate::plugin_runtime::events::ConfigChanged {
                            scope: format!("plugin:{plugin_name}"),
                            changes: serde_json::to_value(&table)
                                .unwrap_or(serde_json::Value::Null),
                        });
                    }
                }
                self.handle_config_changes(changes)
            }
        }
    }

    pub(crate) fn set_buffer_user_config(&mut self, buffer_id: BufferId, table: Table) {
        self.set_config(ConfigDomain::UserOverride(buffer_id), table);
    }

    /// Notify editors/views/plugins of config changes.
    pub(super) fn handle_config_changes(&self, changes: Vec<(BufferId, Table)>) {
        for (id, table) in changes {
            let view_id = self
                .views
                .values()
                .find(|v| v.borrow().get_buffer_id() == id)
                .map(|v| v.borrow().get_view_id())
                .unwrap();

            self.make_context(view_id).unwrap().config_changed(&table)
        }
    }
}
