CREATE TABLE account_actor_scopes (
    client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    account TEXT NOT NULL,
    PRIMARY KEY (client_id, account)
) WITHOUT ROWID;

CREATE INDEX memory_identities_account_actor
    ON memory_identities(client_id, account, actor, person_id);

CREATE VIEW account_familiar_actors AS
SELECT f.client_id, f.account, f.actor
FROM account_actor_scopes scope
JOIN kira_familiarity f USING(client_id, account)
WHERE NOT EXISTS (
    SELECT 1 FROM blocked_conversations b
    WHERE (b.client_id,b.account,b.conversation)=(f.client_id,f.account,f.conversation)
);

-- Extend an unambiguous manual binding to all representations of the same account actor.
CREATE VIEW account_actor_links AS
SELECT i.client_id, i.account, i.actor, min(i.person_id) AS person_id
FROM memory_identities i JOIN account_actor_scopes scope USING(client_id, account)
GROUP BY i.client_id, i.account, i.actor
HAVING min(i.person_id)=max(i.person_id);

CREATE VIEW account_familiar_people AS
SELECT link.person_id FROM account_actor_links link
JOIN account_familiar_actors f USING(client_id, account, actor);
