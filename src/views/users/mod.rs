pub mod serializers;
pub mod utils;

use self::{
    serializers::{CreateOrUpdateUserData, PatchUserData, SimpleUser, UserDetail, UserLanguage},
    utils::update_languages,
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use sqlx::{PgConnection, PgPool};

use super::{
    pagination::{Page, Pagination},
    Database,
};
use crate::error::{ApiJson, ApiPath, ApiQuery, AppError};

async fn get_users(
    ApiQuery(pagination): ApiQuery<Pagination>,
    db: Database,
) -> Result<impl IntoResponse, AppError> {
    if let Err(msg) = pagination.validate() {
        return Err(AppError::Validation(msg));
    }

    let users_count = sqlx::query_scalar(r#"SELECT COUNT(*) FROM user_settings"#)
        .fetch_one(&db.0)
        .await?;

    let users = sqlx::query_as::<_, UserDetail>(
        r#"
        SELECT
            user_settings.id,
            user_settings.user_id,
            user_settings.last_name,
            user_settings.first_name,
            user_settings.username,
            user_settings.source,
            user_settings.default_search,
            user_settings.file_name_lang,
            COALESCE(
                ARRAY_AGG(ROW(
                    languages.id,
                    languages.label,
                    languages.code
                )::user_language_type) FILTER (WHERE languages.id IS NOT NULL),
                ARRAY[]::user_language_type[]
            ) AS allowed_langs
        FROM user_settings
        LEFT JOIN users_languages ON user_settings.id = users_languages.user
        LEFT JOIN languages ON users_languages.language = languages.id
        GROUP BY user_settings.id
        ORDER BY user_settings.id ASC
        OFFSET $1
        LIMIT $2
        "#,
    )
    .bind(pagination.skip())
    .bind(pagination.take())
    .fetch_all(&db.0)
    .await?;

    Ok(Json(Page::create(users, users_count, pagination)).into_response())
}

async fn get_user(
    ApiPath(user_id): ApiPath<i64>,
    db: Database,
) -> Result<impl IntoResponse, AppError> {
    let mut conn = db.0.acquire().await?;
    Ok(user_response(fetch_user(&mut conn, user_id).await?))
}

fn user_response(user: Option<UserDetail>) -> Response {
    match user {
        Some(user) => Json(user).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn fetch_user(
    conn: &mut PgConnection,
    user_id: i64,
) -> Result<Option<UserDetail>, sqlx::Error> {
    sqlx::query_as::<_, UserDetail>(
        r#"
        SELECT
            user_settings.id,
            user_settings.user_id,
            user_settings.last_name,
            user_settings.first_name,
            user_settings.username,
            user_settings.source,
            user_settings.default_search,
            user_settings.file_name_lang,
            COALESCE(
                ARRAY_AGG(ROW(
                    languages.id,
                    languages.label,
                    languages.code
                )::user_language_type ORDER BY languages.id) FILTER (WHERE languages.id IS NOT NULL),
                ARRAY[]::user_language_type[]
            ) AS allowed_langs
        FROM user_settings
        LEFT JOIN users_languages ON user_settings.id = users_languages.user
        LEFT JOIN languages ON users_languages.language = languages.id
        WHERE user_settings.user_id = $1
        GROUP BY user_settings.id
        "#,
    )
    .bind(user_id)
    .fetch_optional(conn)
    .await
}

async fn create_or_update_user(
    db: Database,
    ApiJson(data): ApiJson<CreateOrUpdateUserData>,
) -> Result<impl IntoResponse, AppError> {
    if let Err(msg) = data.validate() {
        return Err(AppError::Validation(msg));
    }

    let file_name_lang: &str = data.file_name_lang.as_deref().unwrap_or("normalized");

    let mut tx = db.0.begin().await?;

    let user = sqlx::query_as::<_, SimpleUser>(
        r#"
            INSERT INTO user_settings (user_id, last_name, first_name, username, source, default_search, file_name_lang)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (user_id) DO UPDATE
            SET last_name = $2, first_name = $3, username = $4, source = $5, default_search = $6, file_name_lang = $7
            RETURNING id, user_id, last_name, first_name, username, source, default_search, file_name_lang
        "#,
    )
    .bind(data.user_id)
    .bind(&data.last_name)
    .bind(&data.first_name)
    .bind(&data.username)
    .bind(&data.source)
    .bind(&data.default_search)
    .bind(file_name_lang)
    .fetch_one(&mut *tx)
    .await?;

    // On validation failure `tx` is dropped, rolling back the user upsert too.
    let allowed_langs = update_languages(&mut tx, user.id, &data.allowed_langs).await?;

    tx.commit().await?;

    Ok(Json(UserDetail {
        id: user.id,
        user_id: user.user_id,
        last_name: user.last_name,
        first_name: user.first_name,
        username: user.username,
        source: user.source,
        default_search: user.default_search,
        file_name_lang: user.file_name_lang,
        allowed_langs,
    })
    .into_response())
}

async fn update_activity(
    ApiPath(user_id): ApiPath<i64>,
    db: Database,
) -> Result<impl IntoResponse, AppError> {
    let result = sqlx::query!(
        r#"
        INSERT INTO user_activity ("user", updated)
        SELECT id, NOW() FROM user_settings WHERE user_id = $1
        ON CONFLICT ("user") DO UPDATE
        SET updated = NOW()
        "#,
        user_id,
    )
    .execute(&db.0)
    .await?;

    if result.rows_affected() == 0 {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }

    Ok(StatusCode::OK.into_response())
}

async fn ensure_user(
    pool: &PgPool,
    user_id: i64,
    data: CreateOrUpdateUserData,
) -> Result<UserDetail, AppError> {
    if data.user_id != user_id {
        return Err(AppError::Validation(
            "body user_id must match path user_id".to_string(),
        ));
    }
    data.validate().map_err(AppError::Validation)?;
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO user_settings (user_id, last_name, first_name, username, source, default_search, file_name_lang)
           VALUES ($1, $2, $3, $4, $5, $6, $7)
           ON CONFLICT (user_id) DO NOTHING
           RETURNING id"#,
    )
    .bind(user_id)
    .bind(data.last_name)
    .bind(data.first_name)
    .bind(data.username)
    .bind(data.source)
    .bind(data.default_search)
    .bind(data.file_name_lang.as_deref().unwrap_or("normalized"))
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(id) = inserted {
        update_languages(&mut tx, id, &data.allowed_langs).await?;
    }
    // A separate statement sees a concurrent successful insert after waiting
    // on its uniqueness check above, even if it wasn't in the prior snapshot.
    let user = fetch_user(&mut tx, user_id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    tx.commit().await?;
    Ok(user)
}

async fn ensure_user_handler(
    ApiPath(user_id): ApiPath<i64>,
    db: Database,
    ApiJson(data): ApiJson<CreateOrUpdateUserData>,
) -> Result<Json<UserDetail>, AppError> {
    Ok(Json(ensure_user(&db.0, user_id, data).await?))
}

async fn change_user_language(
    pool: &PgPool,
    user_id: i64,
    code: &str,
    add: bool,
) -> Result<Option<UserDetail>, AppError> {
    let mut tx = pool.begin().await?;
    // Serialize with PATCH's whole-list replacement and the existing upsert.
    let user =
        sqlx::query_scalar::<_, i64>("SELECT id FROM user_settings WHERE user_id = $1 FOR UPDATE")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(user) = user else {
        return Ok(None);
    };
    let language = sqlx::query_scalar::<_, i32>("SELECT id FROM languages WHERE code = $1")
        .bind(code)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(language) = language else {
        return Ok(None);
    };

    let statement = if add {
        r#"INSERT INTO users_languages ("user", language) VALUES ($1, $2)
           ON CONFLICT ("user", language) DO NOTHING"#
    } else {
        // A missing membership is a no-op, even when the user has only one
        // language. The user row lock protects this check through the delete.
        let is_last: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM users_languages WHERE "user" = $1 AND language = $2)
                   AND NOT EXISTS (SELECT 1 FROM users_languages WHERE "user" = $1 AND language <> $2)"#,
        )
        .bind(user)
        .bind(language)
        .fetch_one(&mut *tx)
        .await?;
        if is_last {
            return Err(AppError::Rejection(
                StatusCode::CONFLICT,
                "cannot remove the user's last language".to_string(),
            ));
        }
        r#"DELETE FROM users_languages WHERE "user" = $1 AND language = $2"#
    };
    sqlx::query(statement)
        .bind(user)
        .bind(language)
        .execute(&mut *tx)
        .await?;
    let result = fetch_user(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(result)
}

async fn add_user_language(
    ApiPath((user_id, code)): ApiPath<(i64, String)>,
    db: Database,
) -> Result<Response, AppError> {
    Ok(user_response(
        change_user_language(&db.0, user_id, &code, true).await?,
    ))
}

async fn remove_user_language(
    ApiPath((user_id, code)): ApiPath<(i64, String)>,
    db: Database,
) -> Result<Response, AppError> {
    Ok(user_response(
        change_user_language(&db.0, user_id, &code, false).await?,
    ))
}

/// Serializes patches on the user row, including language replacement, so
/// concurrent changes to separate fields cannot restore a stale profile.
pub async fn patch_user(
    pool: &sqlx::PgPool,
    user_id: i64,
    data: PatchUserData,
) -> Result<Option<UserDetail>, AppError> {
    data.validate().map_err(AppError::Validation)?;
    let mut tx = pool.begin().await?;
    let user = sqlx::query_as::<_, SimpleUser>(
        r#"UPDATE user_settings
        SET default_search = CASE WHEN $2 THEN $3 ELSE default_search END,
            file_name_lang = COALESCE($4, file_name_lang)
        WHERE user_id = $1
        RETURNING id, user_id, last_name, first_name, username, source, default_search, file_name_lang"#,
    )
    .bind(user_id)
    .bind(data.default_search.is_some())
    .bind(data.default_search.flatten())
    .bind(data.file_name_lang)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(user) = user else {
        return Ok(None);
    };
    let allowed_langs = if let Some(languages) = data.allowed_langs {
        update_languages(&mut tx, user.id, &languages).await?
    } else {
        sqlx::query_as::<_, UserLanguage>(
            r#"SELECT languages.id, languages.label, languages.code FROM languages
            JOIN users_languages ON users_languages.language = languages.id
            WHERE users_languages."user" = $1 ORDER BY languages.id"#,
        )
        .bind(user.id)
        .fetch_all(&mut *tx)
        .await?
    };
    tx.commit().await?;
    Ok(Some(UserDetail {
        id: user.id,
        user_id: user.user_id,
        last_name: user.last_name,
        first_name: user.first_name,
        username: user.username,
        source: user.source,
        default_search: user.default_search,
        file_name_lang: user.file_name_lang,
        allowed_langs,
    }))
}

async fn patch_user_handler(
    ApiPath(user_id): ApiPath<i64>,
    db: Database,
    ApiJson(data): ApiJson<PatchUserData>,
) -> Result<axum::response::Response, AppError> {
    Ok(user_response(patch_user(&db.0, user_id, data).await?))
}

pub fn get_router() -> Router {
    Router::new()
        .route("/", get(get_users))
        .route("/{user_id}", get(get_user).patch(patch_user_handler))
        .route("/", post(create_or_update_user))
        .route("/{user_id}/ensure", post(ensure_user_handler))
        .route(
            "/{user_id}/languages/{code}",
            post(add_user_language).delete(remove_user_language),
        )
        .route("/{user_id}/update_activity", post(update_activity))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_data(user_id: i64, username: &str, code: &str) -> CreateOrUpdateUserData {
        CreateOrUpdateUserData {
            user_id,
            last_name: String::new(),
            first_name: String::new(),
            username: username.to_owned(),
            source: "bot".to_owned(),
            default_search: Some("book".to_owned()),
            file_name_lang: None,
            allowed_langs: vec![code.to_owned()],
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn concurrent_ensures_return_the_same_profile_without_overwriting(pool: PgPool) {
        let (first, second) = tokio::join!(
            ensure_user(&pool, 1, user_data(1, "first", "be")),
            ensure_user(&pool, 1, user_data(1, "second", "ru")),
        );
        let first = first.unwrap();
        let second = second.unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(first.username, second.username);
        assert_eq!(first.allowed_langs.len(), 1);
        assert_eq!(second.allowed_langs.len(), 1);
        assert_eq!(first.allowed_langs[0].code, second.allowed_langs[0].code);
        let existing = ensure_user(&pool, 1, user_data(1, "ignored", "invalid"))
            .await
            .unwrap();
        assert_eq!(existing.username, first.username);
        assert_eq!(existing.allowed_langs[0].code, first.allowed_langs[0].code);

        assert!(matches!(
            ensure_user(&pool, 2, user_data(2, "invalid", "invalid")).await,
            Err(AppError::Validation(_))
        ));
        assert!(matches!(
            ensure_user(&pool, 2, user_data(1, "invalid", "be")).await,
            Err(AppError::Validation(_))
        ));
        assert!(fetch_user(&mut pool.acquire().await.unwrap(), 2)
            .await
            .unwrap()
            .is_none());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn language_deltas_preserve_other_languages_and_are_idempotent(pool: PgPool) {
        ensure_user(&pool, 1, user_data(1, "name", "be"))
            .await
            .unwrap();
        change_user_language(&pool, 1, "ru", true).await.unwrap();
        let (added, removed) = tokio::join!(
            change_user_language(&pool, 1, "be", true),
            change_user_language(&pool, 1, "ru", false),
        );
        assert!(added.unwrap().is_some());
        assert!(removed.unwrap().is_some());

        for (code, add) in [("be", true), ("ru", false)] {
            let user = change_user_language(&pool, 1, code, add)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(user.allowed_langs.len(), 1);
            assert_eq!(user.allowed_langs[0].code, "be");
            assert_eq!(user.username, "name");
        }
        for add in [true, false] {
            for (id, code) in [(1, "invalid"), (2, "be")] {
                let user = change_user_language(&pool, id, code, add).await.unwrap();
                assert_eq!(user_response(user).status(), StatusCode::NOT_FOUND);
            }
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn concurrent_removals_cannot_remove_last_language(pool: PgPool) {
        ensure_user(&pool, 1, user_data(1, "name", "ru"))
            .await
            .unwrap();
        change_user_language(&pool, 1, "be", true).await.unwrap();
        let (ru, be) = tokio::join!(
            change_user_language(&pool, 1, "ru", false),
            change_user_language(&pool, 1, "be", false),
        );
        let statuses = [ru, be].map(|result| match result {
            Ok(user) => user_response(user).status(),
            Err(error) => error.into_response().status(),
        });
        assert!(statuses.contains(&StatusCode::OK));
        assert!(statuses.contains(&StatusCode::CONFLICT));
        let user = fetch_user(&mut pool.acquire().await.unwrap(), 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user.allowed_langs.len(), 1);
    }
}
