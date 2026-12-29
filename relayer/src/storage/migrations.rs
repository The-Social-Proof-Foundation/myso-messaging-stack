//! Versioned SQL migrations applied at Postgres connect time.

use sqlx::PgPool;
use tracing::info;

use super::adapter::{StorageError, StorageResult};

const MIGRATIONS: &[(i32, &str)] = &[
    (1, include_str!("../../migrations/001_initial.sql")),
    (2, include_str!("../../migrations/002_membership.sql")),
    (3, include_str!("../../migrations/003_group_features.sql")),
    (
        4,
        include_str!("../../migrations/004_message_nonce_index.sql"),
    ),
    (
        5,
        include_str!("../../migrations/005_message_attribution.sql"),
    ),
    (
        6,
        include_str!("../../migrations/006_agent_messaging_groups.sql"),
    ),
    (
        7,
        include_str!("../../migrations/007_message_reactions.sql"),
    ),
    (
        8,
        include_str!("../../migrations/008_paid_message_escrows.sql"),
    ),
    (9, include_str!("../../migrations/009_workflow_items.sql")),
    (
        10,
        include_str!("../../migrations/010_archive_messages.sql"),
    ),
    (
        11,
        include_str!("../../migrations/011_group_member_receipts.sql"),
    ),
    (12, include_str!("../../migrations/012_system_messages.sql")),
    (
        13,
        include_str!("../../migrations/013_conversation_preferences.sql"),
    ),
    (
        14,
        include_str!("../../migrations/014_message_is_edited.sql"),
    ),
    (
        15,
        include_str!("../../migrations/015_conversation_prefs_hide_online.sql"),
    ),
    (
        16,
        include_str!("../../migrations/016_message_kinds.sql"),
    ),
    (
        17,
        include_str!("../../migrations/017_notification_push.sql"),
    ),
    (
        18,
        include_str!("../../migrations/018_push_token_device_id.sql"),
    ),
    (19, include_str!("../../migrations/019_reports.sql")),
    (
        20,
        include_str!("../../migrations/020_token_transfer_messages.sql"),
    ),
    (
        21,
        include_str!("../../migrations/021_message_signature_version.sql"),
    ),
    (
        22,
        include_str!("../../migrations/022_message_reactions_activity_index.sql"),
    ),
    (
        23,
        include_str!("../../migrations/023_notification_key_certificates.sql"),
    ),
    (24, include_str!("../../migrations/024_content_envelope_v2.sql")),
    (25, include_str!("../../migrations/025_mls_delivery.sql")),
    (26, include_str!("../../migrations/026_mls_multi_device.sql")),
    (27, include_str!("../../migrations/027_mls_device_seen.sql")),
    (28, include_str!("../../migrations/028_mls_backup_segments.sql")),
    (29, include_str!("../../migrations/029_push_retry_queue.sql")),
    (30, include_str!("../../migrations/030_drop_message_reactions.sql")),
    (31, include_str!("../../migrations/031_push_token_single_owner.sql")),
    (32, include_str!("../../migrations/032_device_receipt_keys.sql")),
    (33, include_str!("../../migrations/033_presence_last_active.sql")),
    (34, include_str!("../../migrations/034_push_token_app_bundle.sql")),
    (35, include_str!("../../migrations/035_mls_epoch_keys.sql")),
    (36, include_str!("../../migrations/036_public_groups.sql")),
    (
        37,
        include_str!("../../migrations/037_notification_mode_mentions.sql"),
    ),
    (38, include_str!("../../migrations/038_public_reports.sql")),
    (
        39,
        include_str!("../../migrations/039_public_group_moderators.sql"),
    ),
    (40, include_str!("../../migrations/040_public_moderation.sql")),
    (41, include_str!("../../migrations/041_public_group_creator_count.sql")),
    (42, include_str!("../../migrations/042_public_group_member_joins.sql")),
    (43, include_str!("../../migrations/043_public_media_index.sql")),
    (44, include_str!("../../migrations/044_public_message_reactions.sql")),
    (45, include_str!("../../migrations/045_wallet_privacy_prefs.sql")),
    (46, include_str!("../../migrations/046_public_attachment_dimensions.sql")),
    (47, include_str!("../../migrations/047_public_system_messages.sql")),
    (48, include_str!("../../migrations/048_mls_device_info.sql")),
    (49, include_str!("../../migrations/049_escrow_system_messages.sql")),
    (50, include_str!("../../migrations/050_conversation_archived.sql")),
];

/// Strip line comments, then split into individual SQL statements.
///
/// Prepared statements only accept one command per execute. Comment lines must
/// be removed before splitting on `;` so semicolons inside comments do not
/// fragment statements (e.g. migration v3 header comment).
/// Highest migration version this build applies.
pub fn latest_version() -> i32 {
    MIGRATIONS.iter().map(|(v, _)| *v).max().unwrap_or(0)
}

fn split_sql_statements(sql: &str) -> Vec<String> {
    let without_comments = sql
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");

    without_comments
        .split(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .map(str::to_string)
        .collect()
}

/// Applies pending migrations tracked in `schema_migrations`.
pub async fn run_migrations(pool: &PgPool) -> StorageResult<()> {
    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS schema_migrations (
            version INT PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
        )"#,
    )
    .execute(pool)
    .await
    .map_err(|e| StorageError::OperationFailed(e.to_string()))?;

    for (version, sql) in MIGRATIONS {
        let applied: Option<i32> =
            sqlx::query_scalar("SELECT version FROM schema_migrations WHERE version = $1")
                .bind(version)
                .fetch_optional(pool)
                .await
                .map_err(|e| StorageError::OperationFailed(e.to_string()))?;

        if applied.is_some() {
            continue;
        }

        info!("Applying database migration v{}", version);

        let mut tx = pool
            .begin()
            .await
            .map_err(|e| StorageError::OperationFailed(e.to_string()))?;

        for statement in split_sql_statements(sql) {
            sqlx::query(&statement)
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    StorageError::OperationFailed(format!("migration v{}: {}", version, e))
                })?;
        }

        sqlx::query("INSERT INTO schema_migrations (version) VALUES ($1)")
            .bind(version)
            .execute(&mut *tx)
            .await
            .map_err(|e| StorageError::OperationFailed(e.to_string()))?;

        tx.commit()
            .await
            .map_err(|e| StorageError::OperationFailed(e.to_string()))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::split_sql_statements;

    #[test]
    fn split_initial_migration_into_five_statements() {
        let statements = split_sql_statements(include_str!("../../migrations/001_initial.sql"));
        assert_eq!(statements.len(), 5);
        assert!(statements[0].starts_with("CREATE TABLE IF NOT EXISTS messages"));
        assert!(statements[1].contains("idx_messages_group_order"));
    }
}
