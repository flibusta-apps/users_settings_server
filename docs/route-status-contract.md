# Route status contract

Summary of current status codes for "not found" and donate-notifications routes.

| Route | Status codes |
| --- | --- |
| `GET /users/{user_id}` | `404` if user not found (previously `204`; standardized per spec 04). `200` `Json(UserDetail)` otherwise. |
| `POST /users/{user_id}/ensure` | `200` `Json(UserDetail)` for either an existing or a newly created user. `422` if the payload fails validation or its `user_id` differs from the path. |
| `POST /users/{user_id}/languages/{code}` | `200` `Json(UserDetail)` after adding the language (including if already set). `404` if the user or language code is unknown. No request body. |
| `DELETE /users/{user_id}/languages/{code}` | `200` `Json(UserDetail)` after removing the language (including if already unset). `404` if the user or language code is unknown. `409` if the requested language is the user's last one; nothing is removed. No request body. |
| `POST /users/{user_id}/update_activity` | `404` if user not found. `200` otherwise. |
| `GET /languages/{code}` | `404` if not found (reference behavior, unchanged). |
| `GET /donate_notifications/{chat_id}/is_need_send?is_private=` | `200` `Json(bool)`. Unknown chat -> `true`. Non-atomic; reads then a separate `POST /donate_notifications/{chat_id}` writes, so it may race across concurrent callers/replicas — prefer `try_claim`. |
| `POST /donate_notifications/{chat_id}` | `200`. Marks sent (legacy, kept for backward compatibility). Use paired with `is_need_send` only from a single non-concurrent caller. |
| `POST /donate_notifications/{chat_id}/try_claim?is_private=` | `200` `Json(bool)`. Atomic check-and-mark in one SQL statement; returns `true` iff this call actually claimed the notification slot (fresh insert or the existing row was past its cooldown window), `false` if another caller already holds the slot. Recommended over the `is_need_send` + `mark_sent` pair to avoid duplicate-notification races. |

Note: `book_bot` has not yet migrated to `try_claim` as of this change (informational, no code change required here).

`ensure` accepts the same JSON as `POST /users/`: `user_id`, `last_name`,
`first_name`, `username`, `source`, `allowed_langs` (array of language codes),
and optional `default_search` and `file_name_lang` (defaults to `normalized`
on creation). It never overwrites an existing user or their languages. Language
codes in the request are validated only when creating a user; an unknown code in
that case gives `422` and no user is created. Use `POST /users/` for upserts or
`PATCH /users/{user_id}` for changes that intentionally replace all languages.
The language routes change only the requested code, preserving other settings
and memberships. Concurrent removals cannot remove the last language through
the language route. All three new routes return the same user JSON as
`GET /users/{user_id}`, including `allowed_langs` objects (`id`, `label`, `code`).
