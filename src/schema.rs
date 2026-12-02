diesel::table! {
    nodes (row) {
        row -> BigInt,
        parent -> BigInt,
        name -> Text,
        is_dir -> Bool,
        cid -> Nullable<Text>,
        pickcode -> Nullable<Text>,
        size -> Nullable<BigInt>,
        seen_at -> BigInt,
    }
}

diesel::table! {
    listings (row) {
        row -> BigInt,
        cid -> Text,
        listed_at -> BigInt,
    }
}

diesel::table! {
    absent (row) {
        row -> BigInt,
        seen_at -> BigInt,
    }
}

diesel::table! {
    flat (path) {
        path -> Text,
        cid -> Nullable<Text>,
        pickcode -> Nullable<Text>,
        saved_at -> BigInt,
    }
}

diesel::table! {
    rapid_copies (scope, source_pickcode) {
        scope -> Text,
        source_pickcode -> Text,
        destination_pickcode -> Text,
    }
}

diesel::table! {
    pley_usernames (server, user_id) {
        server -> Text,
        user_id -> Text,
        username -> Text,
    }
}

diesel::table! {
    playback_logins (server, token_hash) {
        server -> Text,
        token_hash -> Text,
        user_id -> Text,
    }
}

diesel::table! {
    personal_115 (server, user_id) {
        server -> Text,
        user_id -> Text,
        cookie -> Text,
        cid -> Text,
        folder -> Text,
    }
}

diesel::table! {
    assigned_115_folders (server, user_id, scope) {
        server -> Text,
        user_id -> Text,
        scope -> Text,
        cid -> Text,
        name -> Text,
    }
}

diesel::table! {
    viewings (key) {
        key -> Text,
        server -> Text,
        user_id -> Text,
        username -> Text,
        item_id -> Text,
        title -> Text,
        series -> Text,
        kind -> Text,
        started_at -> BigInt,
        last_at -> BigInt,
        watched -> Integer,
        position_ticks -> BigInt,
        paused -> Bool,
        stopped -> Bool,
    }
}

diesel::table! {
    media_requests (id) {
        id -> BigInt,
        server -> Text,
        user_id -> Text,
        username -> Text,
        kind -> Text,
        tmdb_id -> BigInt,
        title -> Text,
        poster -> Text,
        status -> Text,
        note -> Text,
        created_at -> BigInt,
        updated_at -> BigInt,
    }
}

diesel::table! {
    portal_favorites (server, user_id, media_key) {
        server -> Text,
        user_id -> Text,
        media_key -> Text,
        kind -> Text,
        media -> Text,
        rating -> Nullable<Double>,
        created_at -> BigInt,
    }
}

diesel::table! {
    request_support (request_id, server, user_id) {
        request_id -> BigInt,
        server -> Text,
        user_id -> Text,
    }
}

diesel::table! {
    portal_notices (id) {
        id -> BigInt,
        server -> Text,
        user_id -> Text,
        title -> Text,
        body -> Text,
        request_id -> Nullable<BigInt>,
        created_at -> BigInt,
    }
}

diesel::table! {
    portal_notice_reads (notice_id, server, user_id) {
        notice_id -> BigInt,
        server -> Text,
        user_id -> Text,
    }
}

diesel::allow_tables_to_appear_in_same_query!(media_requests, request_support);
