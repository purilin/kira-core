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
