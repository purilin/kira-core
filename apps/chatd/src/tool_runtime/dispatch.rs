//! Reauthorize and execute durable actions, handling plugin and attachment results.
use super::*;

impl ToolRuntime {
    pub(crate) async fn dispatch(&self, mut action: Action) -> ActionStatus {
        if !matches!(
            self.inbox.conversation_blocked(&action.target()).await,
            Ok(false)
        ) {
            return ActionStatus::RejectedWith(json!({"code":"conversation_blocked"}));
        }
        if action.client_id == GLOBAL_MEMORY_TARGET {
            if !self.global_memory_enabled()
                || action.tool.as_deref() != Some(GLOBAL_MEMORY_TOOL)
                || action.effect != Some(EffectKind::Read)
            {
                return ActionStatus::RejectedWith(json!({"code":"memory_search_disabled"}));
            }
            let spec = global_memory_spec();
            let Some(filters) = action
                .arguments
                .filter(|args| matches_schema(args, &spec.input_schema))
                .and_then(|args| serde_json::from_value::<GlobalMemoryQuery>(args).ok())
            else {
                return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
            };
            if let Err(field) = filters.validate_in_timezone(&self.timezone()) {
                return ActionStatus::RejectedWith(
                    json!({"code":"invalid_arguments","field":field}),
                );
            }
            return match self
                .inbox
                .global_memory_search_in_timezone(action.action_id, &filters, &self.timezone())
                .await
            {
                Ok(data) if self.global_memory_enabled() => {
                    ActionStatus::checked_output(data, &spec.output_schema)
                }
                Ok(_) => ActionStatus::RejectedWith(json!({"code":"memory_search_disabled"})),
                Err(_) => ActionStatus::RejectedWith(json!({"code":"memory_search_failed"})),
            };
        }
        if !self.global_memory_enabled()
            && action.effect != Some(EffectKind::Read)
            && !matches!(
                self.inbox.action_uses_global_memory(action.action_id).await,
                Ok(false)
            )
        {
            return ActionStatus::RejectedWith(json!({"code":"memory_search_disabled"}));
        }
        if !self.authorize_action(&mut action).await {
            return ActionStatus::RejectedWith(json!({"code":"permission_denied"}));
        }
        if !self
            .plugins
            .iter()
            .all(|plugin| plugin.before_tool(&action))
        {
            ActionStatus::Rejected
        } else if action.client_id == integrations::TARGET {
            self.integration(action).await
        } else if action.client_id == chat_core::inbox::behavior::TARGET {
            self.intent(action).await
        } else if action.client_id == crate::image_generation::TARGET {
            let Some(workspace) = self.workspace.clone() else {
                return ActionStatus::RejectedWith(json!({"code":"workspace_unavailable"}));
            };
            self.drawing
                .run(
                    &self.inbox,
                    workspace,
                    &self.settings,
                    &self.platforms,
                    &action,
                )
                .await
        } else if action.client_id == crate::web_fetch::TARGET {
            let browse = self.settings.borrow().tools.web_browse;
            crate::web_fetch::run(action, browse).await
        } else if action.client_id == "host:search" {
            let Some(search) = self.credentials.search() else {
                return ActionStatus::Rejected;
            };
            let spec = search_spec();
            let Some(args) = action
                .arguments
                .filter(|args| matches_schema(args, &spec.input_schema))
            else {
                return ActionStatus::Rejected;
            };
            if action.tool.as_deref() != Some("web_search")
                || action.effect != Some(EffectKind::Read)
            {
                return ActionStatus::Rejected;
            }
            let query = args["query"].as_str().unwrap_or_default().trim();
            if query.is_empty() {
                return ActionStatus::Rejected;
            }
            search
                .run(
                    &self.inbox,
                    crate::web_search::SearchSource::Action(action.action_id),
                    query,
                )
                .await
        } else if action.client_id == "host:status" {
            if action.effect != Some(EffectKind::Read)
                || action.tool.as_deref() != Some("runtime_status")
            {
                return ActionStatus::Rejected;
            }
            let day = time::OffsetDateTime::now_utc().date().to_string();
            let config = self.settings.borrow().clone();
            match self.inbox.runtime_status(&day, &config).await {
                Ok(data) => ActionStatus::checked_output(data, &json!({"type":"object"})),
                Err(_) => ActionStatus::Rejected,
            }
        } else if action.client_id == "host:history" {
            let Some(origin) = &action.origin else {
                return ActionStatus::Rejected;
            };
            let spec = history_spec();
            let Some(args) = action
                .arguments
                .filter(|args| matches_schema(args, &spec.input_schema))
            else {
                return ActionStatus::Rejected;
            };
            if action.tool.as_deref() != Some("history_search")
                || action.effect != Some(EffectKind::Read)
            {
                return ActionStatus::Rejected;
            }
            let Ok(filters) = serde_json::from_value::<HistoryQuery>(args) else {
                return ActionStatus::Rejected;
            };
            match self
                .inbox
                .search_history_in_timezone(origin, &filters, &self.timezone())
                .await
            {
                Ok(data) => ActionStatus::checked_output(data, &spec.output_schema),
                Err(_) => ActionStatus::RejectedWith(json!({"code":"history_search_failed"})),
            }
        } else if action.client_id == Workspace::TARGET {
            let Some(workspace) = self.workspace.clone() else {
                return ActionStatus::Rejected;
            };
            if action.tool.as_deref() == Some("workspace.document") {
                let Some(args) = action.arguments else {
                    return ActionStatus::Rejected;
                };
                if action.effect != Some(EffectKind::Read)
                    || !Workspace::specs().iter().any(|s| {
                        s.id == "workspace.document" && matches_schema(&args, &s.input_schema)
                    })
                {
                    return ActionStatus::Rejected;
                }
                return workspace
                    .document(
                        args["path"].as_str().unwrap().to_owned(),
                        args["page"].as_u64().unwrap_or(1),
                        args["offset"].as_u64().unwrap_or(0) as usize,
                    )
                    .await;
            }
            if action.tool.as_deref() == Some(Workspace::SAVE_ATTACHMENT) {
                return self.save_attachment(workspace, action).await;
            }
            if action.tool.as_deref() == Some(Workspace::UPLOAD) {
                let Some(origin) = action.origin.as_ref() else {
                    return ActionStatus::Rejected;
                };
                let spec = Workspace::upload_spec();
                let Some(args) = action
                    .arguments
                    .as_ref()
                    .filter(|args| matches_schema(args, &spec.input_schema))
                else {
                    return ActionStatus::Rejected;
                };
                if action.effect != Some(spec.effect)
                    || !self.platforms.supports_upload(origin).await
                {
                    return ActionStatus::Rejected;
                }
                let Ok(permit) = self.upload_slots.clone().try_acquire_owned() else {
                    return ActionStatus::RejectedWith(json!({"code":"upload_busy"}));
                };
                let path = args["path"].as_str().expect("validated path").to_owned();
                let upload =
                    match tokio::task::spawn_blocking(move || workspace.snapshot(&path)).await {
                        Ok(Ok(upload)) => upload,
                        Ok(Err(error)) if error.kind() == std::io::ErrorKind::FileTooLarge => {
                            return ActionStatus::RejectedWith(json!({"code":"too_large"}));
                        }
                        _ => return ActionStatus::RejectedWith(json!({"code":"file_unavailable"})),
                    };
                action.client_id.clone_from(&origin.client_id);
                action.account.clone_from(&origin.account);
                action.conversation.clone_from(&origin.conversation);
                let platforms = self.platforms.clone();
                let inbox = self.inbox.clone();
                let plugins = self.plugins.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let id = action.action_id;
                    let result = platforms
                        .dispatch(
                            action,
                            Some(crate::platforms::Transfer::File(upload)),
                            UPLOAD_TIMEOUT,
                        )
                        .await;
                    if let Err(error) = inbox.record_action(id, &result).await {
                        tracing::error!(event = "file.upload_record_failed", action_id = id, %error);
                    } else {
                        for plugin in plugins.iter() {
                            plugins.observe(plugin, || plugin.after_tool(id, &result));
                        }
                        tracing::info!(event = "file.upload_completed", action_id = id);
                    }
                });
                return ActionStatus::Deferred;
            }
            tokio::task::spawn_blocking(move || workspace.execute(&action))
                .await
                .unwrap_or(ActionStatus::Rejected)
        } else if let Some(plugin_id) = action.client_id.strip_prefix("plugin:") {
            self.call_plugin(plugin_id, &action)
                .unwrap_or(ActionStatus::Rejected)
        } else {
            let timeout = if action.effect == Some(EffectKind::Read) {
                Duration::from_secs(10)
            } else {
                Duration::from_secs(self.settings.borrow().server.write_action_timeout_secs)
            };
            let upload = if action.tool.is_none() && (action.voice || action.sticker_id.is_some()) {
                self.prepare_media(&mut action).await
            } else {
                None
            };
            self.platforms.dispatch(action, upload, timeout).await
        }
    }

    async fn save_attachment(&self, workspace: Arc<Workspace>, mut action: Action) -> ActionStatus {
        let spec = Workspace::sticker_save_spec();
        let Some(args) = action
            .arguments
            .as_ref()
            .filter(|args| matches_schema(args, &spec.input_schema))
        else {
            return ActionStatus::Rejected;
        };
        let Some(origin) = action.origin.clone() else {
            return ActionStatus::Rejected;
        };
        let id = args["id"].as_str().expect("validated id").to_owned();
        let path = args["path"].as_str().expect("validated path").to_owned();
        let reject = |code: &str| ActionStatus::RejectedWith(json!({"code":code}));
        if action.effect != Some(EffectKind::Write) || !Workspace::valid_destination(&path) {
            return reject("invalid_path");
        }
        if !self.platforms.supports_attachment_fetch(&origin).await {
            return reject("attachment_fetch_unsupported");
        }
        let Ok(Some(source)) = self
            .inbox
            .action_attachment_source(&origin, &id, action.action_id)
            .await
        else {
            return reject("attachment_unavailable");
        };
        let favorite = args
            .get("sticker")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        if favorite.is_some()
            && (!source.sticker || !self.platforms.reply_media(&origin).await.stickers)
        {
            return reject("not_a_sticker");
        }
        let bytes = match self
            .platforms
            .fetch_attachment(&source, action.authority.as_ref())
            .await
        {
            Ok(media) => media.bytes,
            Err(reason) => return reject(reason.as_str()),
        };
        let (bytes, approval) = if let Some(description) = favorite {
            let Ok((bytes, digest, mime)) = crate::stickers::validate(bytes).await else {
                return reject("invalid_sticker");
            };
            (bytes, Some((digest, mime, description)))
        } else {
            (bytes, None)
        };
        let size = bytes.len();
        let destination = path.clone();
        let staged =
            tokio::task::spawn_blocking(move || workspace.stage_attachment(&destination, &bytes))
                .await;
        let staged = match staged {
            Ok(Ok(staged)) => staged,
            Ok(Err(err)) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return reject("already_exists");
            }
            _ => return reject("file_operation_failed"),
        };
        // Either the user or the adapter may withdraw access while bytes are in transit.
        if !self.authorize_action(&mut action).await {
            return reject("permission_denied");
        }
        if !matches!(
            self.inbox
                .action_attachment_source(&origin, &id, action.action_id)
                .await,
            Ok(Some(_))
        ) {
            return reject("attachment_unavailable");
        }
        match staged.publish_new() {
            Ok(()) => {
                let mut result = json!({"path":path,"size_bytes":size});
                if let Some((digest, mime, description)) = approval {
                    result["sticker_id"] = json!(
                        self.inbox
                            .save_sticker(
                                Some((&origin, source.seq)),
                                &path,
                                &digest,
                                mime,
                                &description
                            )
                            .await
                            .ok()
                            .flatten()
                    );
                }
                ActionStatus::SucceededWith(result)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => reject("already_exists"),
            Err(_) => reject("file_operation_failed"),
        }
    }

    fn call_plugin(&self, id: &str, action: &Action) -> Option<ActionStatus> {
        let plugin = self.plugins.iter().find(|plugin| plugin.id() == id)?;
        let spec = plugin
            .tools()
            .into_iter()
            .find(|spec| Some(spec.id.as_str()) == action.tool.as_deref())?;
        let args = action.arguments.as_ref()?;
        if Some(spec.effect) != action.effect || !matches_schema(args, &spec.input_schema) {
            return None;
        }
        Some(match plugin.tool(&spec.id, args)? {
            ActionStatus::SucceededWith(data) => {
                ActionStatus::checked_output(data, &spec.output_schema)
            }
            result => result,
        })
    }
}
