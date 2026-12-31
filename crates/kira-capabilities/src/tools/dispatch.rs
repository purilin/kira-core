//! Reauthorize and route durable actions to host handlers, plugins, or platforms.
use super::*;

impl ToolRuntime {
    pub async fn dispatch(&self, mut action: Action) -> ActionStatus {
        if !matches!(
            self.inbox.conversation_blocked(&action.target()).await,
            Ok(false)
        ) || (action.origin.as_ref().is_some_and(|origin| origin != &action.target())
            && !matches!(
                self.inbox
                    .conversation_blocked(action.origin.as_ref().unwrap())
                    .await,
                Ok(false)
            ))
        {
            return ActionStatus::RejectedWith(json!({"code":"conversation_blocked"}));
        }
        if action.client_id == GLOBAL_MEMORY_TARGET {
            return self.dispatch_global_memory(action).await;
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
        if !self.plugins.iter().all(|plugin| plugin.before_tool(&action)) {
            return ActionStatus::RejectedWith(json!({"code":"plugin_rejected"}));
        }

        match action.client_id.as_str() {
            integrations::TARGET => self.integration(action).await,
            chat_core::inbox::behavior::TARGET => self.intent(action).await,
            crate::ai::image::TARGET => self.dispatch_drawing(action).await,
            crate::web_fetch::TARGET => match action.tool.as_deref() {
                Some(crate::web_download::TOOL) => {
                    let tools = self.settings.borrow().tools.clone();
                    crate::web_download::run(action, self.workspace.clone(), &tools).await
                }
                _ => {
                    let browse = self.settings.borrow().tools.web_browse;
                    crate::web_fetch::run(action, browse).await
                }
            },
            super::SEARCH_TARGET => self.dispatch_web_search(action).await,
            super::STATUS_TARGET => self.dispatch_runtime_status(&action).await,
            super::HISTORY_TARGET => self.dispatch_history_search(action).await,
            Workspace::TARGET => self.dispatch_workspace(action).await,
            client_id if client_id.starts_with("plugin:") => self
                .call_plugin(&client_id["plugin:".len()..], &action)
                .unwrap_or_else(|| ActionStatus::RejectedWith(json!({"code":"plugin_unavailable"}))),
            _ => self.dispatch_platform(action).await,
        }
    }

    async fn dispatch_global_memory(&self, action: Action) -> ActionStatus {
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
            return ActionStatus::RejectedWith(json!({"code":"invalid_arguments","field":field}));
        }
        match self
            .inbox
            .global_memory_search_in_timezone(action.action_id, &filters, &self.timezone())
            .await
        {
            Ok(data) if self.global_memory_enabled() => {
                ActionStatus::checked_output(data, &spec.output_schema)
            }
            Ok(_) => ActionStatus::RejectedWith(json!({"code":"memory_search_disabled"})),
            Err(_) => ActionStatus::RejectedWith(json!({"code":"memory_search_failed"})),
        }
    }

    async fn dispatch_drawing(&self, mut action: Action) -> ActionStatus {
        let Some(workspace) = self.workspace.clone() else {
            return ActionStatus::RejectedWith(json!({"code":"workspace_unavailable"}));
        };
        let status = self
            .drawing
            .run(
                &self.inbox,
                workspace.clone(),
                &self.settings,
                &self.platforms,
                &action,
            )
            .await;
        let ActionStatus::SucceededWith(mut data) = status else {
            return status;
        };
        let send_to_chat = action
            .arguments
            .as_ref()
            .and_then(|args| args.get("send_to_chat"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        if !send_to_chat {
            data["sent_to_chat"] = json!(false);
            return ActionStatus::SucceededWith(data);
        }
        let Some(origin) = action.origin.clone() else {
            data["sent_to_chat"] = json!(false);
            data["upload_error"] = json!("missing_origin");
            return ActionStatus::SucceededWith(data);
        };
        let Some(path) = data["path"].as_str().map(str::to_owned) else {
            data["sent_to_chat"] = json!(false);
            data["upload_error"] = json!("file_unavailable");
            return ActionStatus::SucceededWith(data);
        };
        if !self.platforms.supports_upload(&origin).await {
            data["sent_to_chat"] = json!(false);
            data["upload_error"] = json!("upload_unsupported");
            return ActionStatus::SucceededWith(data);
        }
        action.client_id = Workspace::TARGET.into();
        action.tool = Some(Workspace::UPLOAD.into());
        action.effect = Some(Workspace::upload_spec().effect);
        action.arguments = Some(json!({"path": path}));
        if !self.authorize_action(&mut action).await {
            data["sent_to_chat"] = json!(false);
            data["upload_error"] = json!("upload_permission_denied");
            return ActionStatus::SucceededWith(data);
        }
        let Ok(_permit) = self.upload_slots.clone().try_acquire_owned() else {
            data["sent_to_chat"] = json!(false);
            data["upload_error"] = json!("upload_busy");
            return ActionStatus::SucceededWith(data);
        };
        let snap_origin = origin.clone();
        let upload = match tokio::task::spawn_blocking(move || {
            workspace.snapshot_scoped(&snap_origin, &path)
        })
        .await
        {
            Ok(Ok(upload)) => upload,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::FileTooLarge => {
                data["sent_to_chat"] = json!(false);
                data["upload_error"] = json!("too_large");
                return ActionStatus::SucceededWith(data);
            }
            _ => {
                data["sent_to_chat"] = json!(false);
                data["upload_error"] = json!("file_unavailable");
                return ActionStatus::SucceededWith(data);
            }
        };
        action.client_id.clone_from(&origin.client_id);
        action.account.clone_from(&origin.account);
        action.conversation.clone_from(&origin.conversation);
        let upload_status = self
            .platforms
            .dispatch(
                action,
                Some(crate::platforms::Transfer::File(upload)),
                UPLOAD_TIMEOUT,
            )
            .await;
        match upload_status {
            ActionStatus::Succeeded | ActionStatus::SucceededWith(_) => {
                data["sent_to_chat"] = json!(true);
            }
            ActionStatus::RejectedWith(err) => {
                data["sent_to_chat"] = json!(false);
                data["upload_error"] = err
                    .get("code")
                    .cloned()
                    .unwrap_or_else(|| json!("upload_failed"));
            }
            _ => {
                data["sent_to_chat"] = json!(false);
                data["upload_error"] = json!("upload_failed");
            }
        }
        ActionStatus::SucceededWith(data)
    }

    async fn dispatch_web_search(&self, action: Action) -> ActionStatus {
        let Some(search) = self.credentials.search() else {
            return ActionStatus::RejectedWith(json!({"code":"search_not_configured"}));
        };
        let spec = search_spec();
        let Some(args) = action
            .arguments
            .filter(|args| matches_schema(args, &spec.input_schema))
        else {
            return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
        };
        if action.tool.as_deref() != Some("web_search") || action.effect != Some(EffectKind::Read) {
            return ActionStatus::RejectedWith(json!({"code":"invalid_tool_call"}));
        }
        let query = args["query"].as_str().unwrap_or_default().trim();
        if query.is_empty() {
            return ActionStatus::RejectedWith(json!({"code":"empty_query"}));
        }
        search
            .run(
                &self.inbox,
                crate::web_search::SearchSource::Action(action.action_id),
                query,
            )
            .await
    }

    async fn dispatch_runtime_status(&self, action: &Action) -> ActionStatus {
        if action.effect != Some(EffectKind::Read)
            || action.tool.as_deref() != Some("runtime_status")
        {
            return ActionStatus::RejectedWith(json!({"code":"invalid_tool_call"}));
        }
        let day = chat_core::clock::utc_today();
        let config = self.settings.borrow().clone();
        match self.inbox.runtime_status(&day, &config).await {
            Ok(data) => ActionStatus::checked_output(data, &json!({"type":"object"})),
            Err(_) => ActionStatus::RejectedWith(json!({"code":"runtime_status_failed"})),
        }
    }

    async fn dispatch_history_search(&self, action: Action) -> ActionStatus {
        let Some(origin) = &action.origin else {
            return ActionStatus::RejectedWith(json!({"code":"missing_origin"}));
        };
        let spec = history_spec();
        let Some(args) = action
            .arguments
            .filter(|args| matches_schema(args, &spec.input_schema))
        else {
            return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
        };
        if action.tool.as_deref() != Some("history_search")
            || action.effect != Some(EffectKind::Read)
        {
            return ActionStatus::RejectedWith(json!({"code":"invalid_tool_call"}));
        }
        let Ok(filters) = serde_json::from_value::<HistoryQuery>(args) else {
            return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
        };
        match self
            .inbox
            .search_history_in_timezone(origin, &filters, &self.timezone())
            .await
        {
            Ok(data) => ActionStatus::checked_output(data, &spec.output_schema),
            Err(_) => ActionStatus::RejectedWith(json!({"code":"history_search_failed"})),
        }
    }

    async fn dispatch_workspace(&self, mut action: Action) -> ActionStatus {
        let Some(workspace) = self.workspace.clone() else {
            return ActionStatus::RejectedWith(json!({"code":"workspace_unavailable"}));
        };
        match action.tool.as_deref() {
            Some("workspace.document") => {
                let Some(args) = action.arguments else {
                    return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
                };
                if action.effect != Some(EffectKind::Read)
                    || !Workspace::specs().iter().any(|s| {
                        s.id == "workspace.document" && matches_schema(&args, &s.input_schema)
                    })
                {
                    return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
                }
                let Some(path) = args["path"].as_str() else {
                    return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
                };
                let Some(origin) = action.origin.clone() else {
                    return ActionStatus::RejectedWith(json!({"code":"missing_origin"}));
                };
                workspace
                    .document_scoped(
                        origin,
                        path.to_owned(),
                        args["page"].as_u64().unwrap_or(1),
                        args["offset"].as_u64().unwrap_or(0) as usize,
                    )
                    .await
            }
            Some(Workspace::SAVE_ATTACHMENT) => self.save_attachment(workspace, action).await,
            Some(Workspace::SAVE_STICKER) => self.save_workspace_sticker(workspace, action).await,
            Some(Workspace::UPLOAD) => {
                let Some(origin) = action.origin.as_ref() else {
                    return ActionStatus::RejectedWith(json!({"code":"missing_origin"}));
                };
                let spec = Workspace::upload_spec();
                let Some(args) = action
                    .arguments
                    .as_ref()
                    .filter(|args| matches_schema(args, &spec.input_schema))
                else {
                    return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
                };
                if action.effect != Some(spec.effect) {
                    return ActionStatus::RejectedWith(json!({"code":"invalid_tool_call"}));
                }
                if !self.platforms.supports_upload(origin).await {
                    return ActionStatus::RejectedWith(json!({"code":"upload_unsupported"}));
                }
                let Ok(permit) = self.upload_slots.clone().try_acquire_owned() else {
                    return ActionStatus::RejectedWith(json!({"code":"upload_busy"}));
                };
                let path = args["path"].as_str().expect("validated path").to_owned();
                let snap_origin = origin.clone();
                let upload = match tokio::task::spawn_blocking(move || {
                    workspace.snapshot_scoped(&snap_origin, &path)
                })
                .await
                {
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
                ActionStatus::Deferred
            }
            _ => tokio::task::spawn_blocking(move || workspace.execute(&action))
                .await
                .unwrap_or_else(|_| ActionStatus::RejectedWith(json!({"code":"workspace_task_failed"}))),
        }
    }

    async fn dispatch_platform(&self, mut action: Action) -> ActionStatus {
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

    async fn save_attachment(&self, workspace: Arc<Workspace>, mut action: Action) -> ActionStatus {
        let spec = Workspace::sticker_save_spec();
        let Some(args) = action
            .arguments
            .as_ref()
            .filter(|args| matches_schema(args, &spec.input_schema))
        else {
            return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
        };
        let Some(origin) = action.origin.clone() else {
            return ActionStatus::RejectedWith(json!({"code":"missing_origin"}));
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
        if favorite.is_some() && !self.platforms.reply_media(&origin).await.stickers {
            return reject("stickers_unsupported");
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
            let Ok((bytes, digest, mime)) = crate::workspace::stickers::validate(bytes).await else {
                return reject("invalid_sticker");
            };
            (bytes, Some((digest, mime, description)))
        } else {
            (bytes, None)
        };
        let size = bytes.len();
        let destination = path.clone();
        let stage_origin = origin.clone();
        let physical_sticker_path = workspace.resolve_physical(&origin, &path).ok();
        let staged = tokio::task::spawn_blocking(move || {
            workspace.stage_attachment_scoped(&stage_origin, &destination, &bytes)
        })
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
                    let stored_path = physical_sticker_path.as_deref().unwrap_or(&path);
                    match self
                        .inbox
                        .save_sticker(
                            Some((&origin, source.seq)),
                            stored_path,
                            &digest,
                            mime,
                            &description,
                        )
                        .await
                    {
                        Ok(Some(sticker_id)) => {
                            result["sticker_id"] = json!(sticker_id);
                        }
                        _ => {
                            result["sticker_saved"] = json!(false);
                            result["sticker_error"] = json!("invalid_sticker_description");
                        }
                    }
                }
                ActionStatus::SucceededWith(result)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => reject("already_exists"),
            Err(_) => reject("file_operation_failed"),
        }
    }

    async fn save_workspace_sticker(
        &self,
        workspace: Arc<Workspace>,
        action: Action,
    ) -> ActionStatus {
        let spec = Workspace::save_workspace_sticker_spec();
        let Some(args) = action
            .arguments
            .as_ref()
            .filter(|args| matches_schema(args, &spec.input_schema))
        else {
            return ActionStatus::RejectedWith(json!({"code":"invalid_arguments"}));
        };
        let reject = |code: &str| ActionStatus::RejectedWith(json!({"code":code}));
        if action.effect != Some(spec.effect) {
            return reject("invalid_tool_call");
        }
        let path = args["path"].as_str().expect("validated path").to_owned();
        let description = args["sticker"]
            .as_str()
            .expect("validated sticker")
            .trim()
            .to_owned();
        if description.is_empty() {
            return reject("invalid_arguments");
        }
        let Some(origin) = action.origin.clone() else {
            return reject("missing_origin");
        };
        let read_path = path.clone();
        let read_ws = workspace.clone();
        let file = match tokio::task::spawn_blocking(move || {
            read_ws.snapshot_bounded_scoped::<{ crate::workspace::stickers::LIMIT }>(
                &origin,
                &read_path,
            )
        })
        .await
        {
            Ok(Ok(file)) => file,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::FileTooLarge => {
                return reject("too_large");
            }
            _ => return reject("file_unavailable"),
        };
        let Ok((validated_bytes, digest, mime)) =
            crate::workspace::stickers::validate(file.bytes.to_vec()).await
        else {
            return reject("invalid_sticker");
        };
        let ext = match mime {
            "image/webp" => "webp",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            _ => "png",
        };
        let mat_digest = digest.clone();
        let Ok(Ok(sticker_path)) = tokio::task::spawn_blocking(move || {
            workspace.materialize_sticker(&validated_bytes, &mat_digest, ext)
        })
        .await
        else {
            return reject("file_operation_failed");
        };
        let Ok(Some(sticker_id)) = self
            .inbox
            .save_sticker(None, &sticker_path, &digest, mime, &description)
            .await
        else {
            return reject("invalid_arguments");
        };
        ActionStatus::SucceededWith(json!({
            "path": sticker_path,
            "sticker_id": sticker_id,
            "mime": mime,
            "shared": true
        }))
    }

    fn call_plugin(&self, id: &str, action: &Action) -> Option<ActionStatus> {
        let plugin = self.plugins.iter().find(|plugin| plugin.id() == id)?;
        let spec = plugin
            .tools()
            .into_iter()
            .find(|spec| Some(spec.id.as_str()) == action.tool.as_deref())?;
        let Some(args) = action.arguments.as_ref() else {
            return Some(ActionStatus::RejectedWith(
                json!({"code":"invalid_arguments","detail":"missing arguments object"}),
            ));
        };
        if Some(spec.effect) != action.effect {
            return Some(ActionStatus::RejectedWith(json!({"code":"invalid_tool_call"})));
        }
        if let Err(detail) = chat_core::catalog::validate_schema(args, &spec.input_schema) {
            return Some(ActionStatus::RejectedWith(
                json!({"code":"invalid_arguments","detail":detail}),
            ));
        }
        Some(match plugin.tool(&spec.id, args)? {
            ActionStatus::SucceededWith(data) => {
                ActionStatus::checked_output(data, &spec.output_schema)
            }
            result => result,
        })
    }
}
