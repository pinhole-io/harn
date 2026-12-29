use super::*;

impl Runtime {
    /// Load one directory on a new thread.
    pub fn open(dir: PathBuf) -> Result<Self, LuaError> {
        Self::open_dirs(vec![dir])
    }

    /// Load `dirs` in order. The first directory is the user directory.
    pub fn open_dirs(dirs: Vec<PathBuf>) -> Result<Self, LuaError> {
        if dirs.is_empty() {
            return Err(LuaError::Message("no lua directory".to_string()));
        }
        let (tx, rx) = mpsc::channel();
        let ready_tx = tx.clone();
        drop(tx);
        let thread = spawn_thread(rx, dirs.clone())?;
        let runtime = Self {
            tx: Mutex::new(Some(ready_tx)),
            thread: Mutex::new(Some(thread)),
            dirs,
        };
        runtime.call(JobKind::Ping)?;
        Ok(runtime)
    }

    /// Reload when a source file changed.
    pub fn reload_if_changed(&self) -> Result<Reload, LuaError> {
        match self.call(JobKind::Reload)? {
            JobReply::Reload(outcome) => Ok(outcome),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Overlay from `harn.config`.
    pub fn config(&self) -> Result<ConfigOverlay, LuaError> {
        match self.call(JobKind::Config)? {
            JobReply::Config(overlay) => Ok(overlay),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Permission spec from `harn.permissions`.
    pub fn permission_spec(&self) -> Result<PermissionSpec, LuaError> {
        match self.call(JobKind::Permissions)? {
            JobReply::Permissions(spec) => Ok(spec),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Automations from `harn.every` and `harn.on`.
    pub fn automations(&self) -> Result<Vec<AutomationSpec>, LuaError> {
        match self.call(JobKind::Automations)? {
            JobReply::Automations(specs) => Ok(specs),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }

    /// Run `on_prompt`.
    pub fn prepare_prompt(&self, session: &str, text: &str) -> Result<PromptEffect, LuaError> {
        match self.call(JobKind::Prompt {
            session: session.to_string(),
            text: text.to_string(),
        })? {
            JobReply::Prompt(effect) => Ok(effect),
            _ => Err(LuaError::Message("unexpected lua reply".to_string())),
        }
    }
}

impl Loaded {
    pub(super) fn open(dirs: &[PathBuf]) -> Result<Self, LuaError> {
        let libs = StdLib::COROUTINE | StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::MATH;
        let lua = Lua::new_with(libs, LuaOptions::default()).map_err(lua_message)?;
        let budget = Arc::new(Mutex::new(None));
        let overlay_slot = Arc::new(Mutex::new(ConfigOverlay::default()));
        let permissions_slot = Arc::new(Mutex::new(PermissionSpec::default()));
        let automations_slot = Arc::new(Mutex::new(Vec::new()));
        let tools_slot = Arc::new(Mutex::new(Vec::new()));
        let policy_slot = Arc::new(Mutex::new(crate::PolicySpec::default()));
        host::install_host(
            &lua,
            host::HostSlots {
                overlay: Arc::clone(&overlay_slot),
                permissions: Arc::clone(&permissions_slot),
                automations: Arc::clone(&automations_slot),
                tools: Arc::clone(&tools_slot),
                policy: Arc::clone(&policy_slot),
            },
            Arc::clone(&budget),
        )?;
        let list = lua.create_table().map_err(lua_message)?;
        lua.set_named_registry_value("harn_middleware", list)
            .map_err(lua_message)?;
        let mut files = Vec::new();
        let mut user_permissions = PermissionSpec::default();
        let mut user_policy = crate::PolicySpec::default();
        for (index, dir) in dirs.iter().enumerate() {
            if !dir.is_dir() {
                continue;
            }
            let layer = load::read_files(dir)?;
            load_layer(&lua, &budget, &layer)?;
            files.extend(layer);
            if index == 0 && dirs.len() > 1 {
                user_permissions = permissions_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clone();
                *permissions_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = PermissionSpec::default();
                user_policy = policy_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clone();
                *policy_slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = crate::PolicySpec::default();
            }
        }
        let package_permissions = if dirs.len() > 1 {
            permissions_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        } else {
            PermissionSpec::default()
        };
        let permissions = if dirs.len() > 1 {
            user_permissions
        } else {
            permissions_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        };
        Permissions::compile(&permissions)?;
        Permissions::compile(&package_permissions)?;
        let package_policy = if dirs.len() > 1 {
            policy_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        } else {
            crate::PolicySpec::default()
        };
        let policy = if dirs.len() > 1 {
            user_policy
        } else {
            policy_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        };
        crate::PolicySpec::merge(policy.clone(), package_policy.clone())?;
        let overlay = overlay_slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let automations = automations_slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let tools = tools_slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        Ok(Self {
            lua,
            budget,
            overlay,
            permissions,
            package_permissions,
            policy,
            package_policy,
            automations,
            tools,
            files,
        })
    }
}
