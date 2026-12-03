use super::Inbox;
use crate::catalog::Scope;

impl Inbox {
    pub async fn issue(&self, id: &str, label: &str, digest: &str) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO clients VALUES (?, ?, ?)")
            .bind(id)
            .bind(label)
            .bind(digest)
            .execute(&self.0)
            .await?;
        Ok(())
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
