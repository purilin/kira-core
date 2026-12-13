use super::Inbox;
use crate::catalog::Scope;
use std::collections::HashSet;

#[derive(Clone, Copy, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorScope {
    #[default]
    Conversation,
    Account,
}

impl Inbox {
    pub async fn set_actor_scope(
        &self,
        client: &str,
        accounts: &HashSet<String>,
        scope: ActorScope,
    ) -> Result<(), sqlx::Error> {
        let statement = match scope {
            ActorScope::Account => {
                "INSERT INTO account_actor_scopes(client_id,account)
                 SELECT ?1,value FROM json_each(?2) WHERE true ON CONFLICT DO NOTHING"
            }
            ActorScope::Conversation => {
                "DELETE FROM account_actor_scopes WHERE client_id=?1
                 AND account IN (SELECT value FROM json_each(?2))"
            }
        };
        sqlx::query(statement)
            .bind(client)
            .bind(
                serde_json::to_string(accounts)
                    .map_err(|error| sqlx::Error::Encode(error.into()))?,
            )
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn issue(&self, id: &str, label: &str, digest: &str) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO clients VALUES (?, ?, ?)")
            .bind(id)
            .bind(label)
            .bind(digest)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn clients(&self) -> Result<Vec<(String, String)>, sqlx::Error> {
        sqlx::query_as("SELECT id, label FROM clients ORDER BY label")
            .fetch_all(&self.0)
            .await
    }

    /// Update in place so rotation preserves grants. None removes the client.
    pub async fn change_client_token(
        &self,
        id: &str,
        digest: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let query = match digest {
            Some(hash) => {
                sqlx::query("UPDATE clients SET token_digest = ? WHERE id = ?").bind(hash)
            }
            None => sqlx::query("DELETE FROM clients WHERE id = ?"),
        };
        Ok(query.bind(id).execute(&self.0).await?.rows_affected() == 1)
    }

    pub async fn revoke(&self, label: &str) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("DELETE FROM clients WHERE label = ?")
            .bind(label)
            .execute(&self.0)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn authenticate(&self, digest: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT id FROM clients WHERE token_digest = ?")
            .bind(digest)
            .fetch_optional(&self.0)
            .await
    }

    pub async fn authenticates_client(&self, client: &str, digest: &str) -> bool {
        matches!(self.authenticate(digest).await, Ok(Some(id)) if id == client)
    }

    pub async fn client_label(&self, id: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT label FROM clients WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.0)
            .await
    }

    pub async fn client_id(&self, label: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT id FROM clients WHERE label = ?")
            .bind(label)
            .fetch_optional(&self.0)
            .await
    }

    pub async fn set_tool_grant(
        &self,
        origin: &Scope,
        target: &Scope,
        tool: &str,
        enabled: bool,
    ) -> Result<(), sqlx::Error> {
        let statement = if enabled {
            "INSERT OR IGNORE INTO tool_grants VALUES (?, ?, ?, ?, ?, ?, ?)"
        } else {
            "DELETE FROM tool_grants WHERE from_client = ? AND from_account = ? AND from_conversation = ?
                AND to_client = ? AND to_account = ? AND to_conversation = ? AND tool = ?"
        };
        sqlx::query(statement)
            .bind(&origin.client_id)
            .bind(&origin.account)
            .bind(&origin.conversation)
            .bind(&target.client_id)
            .bind(&target.account)
            .bind(&target.conversation)
            .bind(tool)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn tool_grants(&self, origin: &Scope) -> Result<Vec<(Scope, String)>, sqlx::Error> {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT to_client, to_account, to_conversation, tool FROM tool_grants
             WHERE from_client = ? AND from_account = ? AND from_conversation = ?
             ORDER BY to_client, to_account, to_conversation, tool LIMIT 128",
        )
        .bind(&origin.client_id)
        .bind(&origin.account)
        .bind(&origin.conversation)
        .fetch_all(&self.0)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(client_id, account, conversation, tool)| {
                (
                    Scope {
                        client_id,
                        account,
                        conversation,
                    },
                    tool,
                )
            })
            .collect())
    }

    pub async fn tool_allowed(
        &self,
        origin: &Scope,
        target: &Scope,
        tool: &str,
    ) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tool_grants WHERE from_client = ? AND from_account = ?
            AND from_conversation = ? AND to_client = ? AND to_account = ? AND to_conversation = ? AND tool = ?)")
            .bind(&origin.client_id).bind(&origin.account).bind(&origin.conversation)
            .bind(&target.client_id).bind(&target.account).bind(&target.conversation).bind(tool)
            .fetch_one(&self.0).await
    }
}

impl Inbox {
    pub async fn set_same_scope_read(
        &self,
        client: &str,
        account: &str,
        tool: &str,
        enabled: bool,
    ) -> Result<(), sqlx::Error> {
        if account.trim().is_empty()
            || tool.is_empty()
            || tool.len() > 64
            || !tool
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(sqlx::Error::Protocol(
                "invalid account or capability ID".into(),
            ));
        }
        let query = if enabled {
            "INSERT INTO same_scope_reads VALUES (?, ?, ?) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM same_scope_reads WHERE client_id=? AND account=? AND tool=?"
        };
        sqlx::query(query)
            .bind(client)
            .bind(account)
            .bind(tool)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn same_scope_reads(&self, origin: &Scope) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT tool FROM same_scope_reads WHERE client_id=? AND account=? ORDER BY tool LIMIT 128")
            .bind(&origin.client_id).bind(&origin.account).fetch_all(&self.0).await
    }

    pub async fn can_call_tool(
        &self,
        origin: &Scope,
        target: &Scope,
        tool: &str,
        effect: crate::catalog::EffectKind,
    ) -> Result<bool, sqlx::Error> {
        if self.tool_allowed(origin, target, tool).await? {
            return Ok(true);
        }
        if origin != target || effect != crate::catalog::EffectKind::Read {
            return Ok(false);
        }
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM same_scope_reads WHERE client_id=? AND account=? AND tool=?)")
            .bind(&origin.client_id).bind(&origin.account).bind(tool).fetch_one(&self.0).await
    }
}

impl Inbox {
    pub async fn require_adapter_roles(&self, client_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO role_adapters VALUES (?) ON CONFLICT DO NOTHING")
            .bind(client_id)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    /// Read both ends of a queued action from the same SQLite snapshot.
    pub async fn route_roles_required(
        &self,
        origin: &str,
        target: &str,
    ) -> Result<(bool, bool), sqlx::Error> {
        if origin == target {
            let required = self.adapter_roles_required(origin).await?;
            return Ok((required, required));
        }
        sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM role_adapters WHERE client_id=?),
                    EXISTS(SELECT 1 FROM role_adapters WHERE client_id=?)",
        )
        .bind(origin)
        .bind(target)
        .fetch_one(&self.0)
        .await
    }

    pub async fn adapter_roles_required(&self, client_id: &str) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM role_adapters WHERE client_id=?)")
            .bind(client_id)
            .fetch_one(&self.0)
            .await
    }

    pub async fn action_actors(&self, action_id: i64) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT DISTINCT e.payload ->> '$.actor'
            FROM actions a JOIN turn_events t ON t.turn_id=a.event_seq JOIN events e ON e.seq=t.event_seq
            WHERE a.action_id=? AND NOT EXISTS (
                SELECT 1 FROM contact_claims c WHERE c.event_seq=a.event_seq)
            ORDER BY 1 LIMIT 33")
            .bind(action_id).fetch_all(&self.0).await
    }
}

impl Inbox {
    pub async fn action_is_private(&self, id: i64) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT coalesce(e.payload ->> '$.conversation_kind'='direct',0)
            FROM actions a JOIN events e ON e.seq=a.event_seq WHERE a.action_id=?",
        )
        .bind(id)
        .fetch_one(&self.0)
        .await
    }

    pub async fn step_actions(
        &self,
        turn: i64,
        step: i64,
    ) -> Result<Vec<(usize, crate::turn::Action)>, sqlx::Error> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT ordinal,json_set(payload,'$.action_id',action_id)
            FROM actions WHERE event_seq=? AND step_no=? ORDER BY ordinal",
        )
        .bind(turn)
        .bind(step)
        .fetch_all(&self.0)
        .await?;
        rows.into_iter()
            .map(|(ordinal, payload)| {
                serde_json::from_str(&payload)
                    .map(|action| (ordinal as usize, action))
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))
            })
            .collect()
    }
}
