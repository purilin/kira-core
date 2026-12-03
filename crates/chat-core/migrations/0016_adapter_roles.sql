CREATE TABLE role_adapters (
    client_id TEXT PRIMARY KEY REFERENCES clients(id) ON DELETE CASCADE
);
