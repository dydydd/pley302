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
        user_agent -> Text,
        playback_device -> Text,

    }
}

diesel::table! {
    viewing_regions (viewing_key) {
        viewing_key -> Text,
        country_code -> Text,
        region -> Text,
    }
}

diesel::joinable!(viewing_regions -> viewings (viewing_key));
diesel::allow_tables_to_appear_in_same_query!(viewings, viewing_regions);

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
        automation_status -> Text,
        automation_note -> Text,
        automation_target -> Text,
        automation_checked_at -> BigInt,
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

diesel::table! {
    media_administration (server) {
        server -> Text,
        token -> Text,
        allowed_agents -> Text,
        blocked_agents -> Text,
    }
}

diesel::table! {
    media_account_expirations (server, user_id) {
        server -> Text,
        user_id -> Text,
        expires_at -> BigInt,
    }
}

diesel::table! {
    account_templates (id) {
        id -> BigInt,
        server -> Text,
        name -> Text,
        valid_days -> Nullable<Integer>,
        all_libraries -> Bool,
        library_ids -> Text,
        permissions -> Text,
        note -> Text,
    }
}

diesel::table! {
    tracked_episodes (server, tmdb_id, season, episode) {
        server -> Text,
        tmdb_id -> BigInt,
        season -> Integer,
        episode -> Integer,
        series_id -> Text,
        series_title -> Text,
        episode_title -> Text,
        air_date -> Text,
        available -> Bool,
        repair_state -> Text,
        checked_at -> BigInt,
    }
}

diesel::table! {
    media_scan_progress (server) {
        server -> Text,
        next_offset -> Integer,
        next_at -> BigInt,
        last_scan -> BigInt,
        error -> Text,
    }
}

diesel::table! {
    moviepilot_submissions (origin, kind, tmdb_id, season) {
        origin -> Text,
        kind -> Text,
        tmdb_id -> BigInt,
        season -> Integer,
        remote_id -> BigInt,
        submitted_at -> BigInt,
        searched_at -> BigInt,
    }
}

diesel::allow_tables_to_appear_in_same_query!(tracked_episodes, portal_favorites);

diesel::table! {
    media_archive_history (id) {
        id -> Text,
        batch -> Text,
        action -> Text,
        status -> Text,
        title -> Text,
        kind -> Nullable<Text>,
        tmdb_id -> Nullable<BigInt>,
        source -> Text,
        mount -> Text,
        target -> Text,
        strm -> Nullable<Text>,
        strm_status -> Nullable<Text>,
        moved -> Bool,
        error -> Nullable<Text>,
        started_at -> BigInt,
        finished_at -> Nullable<BigInt>,
    }
}

diesel::table! {
    media_archive_queue (id) {
        id -> Text,
        scope -> Text,
        path -> Text,
        fingerprint -> Text,
        phase -> Text,
        reason -> Text,
        attempts -> Integer,
        due_at -> BigInt,
        updated_at -> BigInt,
        checkpoint -> Nullable<Text>,
    }
}

diesel::table! {
    index_meta (key) {
        key -> Text,
        value -> Text,
    }
}

diesel::table! {
    drive_tokens (provider) {
        provider -> Text,
        seed -> Text,
        access_token -> Text,
        refresh_token -> Text,
        updated_at -> BigInt,
    }
}

diesel::table! {
    guangya_accounts (server, user_id) {
        server -> Text,
        user_id -> Text,
        username -> Text,
        access_token -> Text,
        refresh_token -> Text,
        folder_id -> Text,
        folder_name -> Text,
        updated_at -> BigInt,
        revision -> Text,
        service_scope -> Text,
    }
}

diesel::table! {
    guangya_copies (server, user_id, revision, source_scope, source_id) {
        server -> Text,
        user_id -> Text,
        revision -> Text,
        source_scope -> Text,
        source_id -> Text,
        target_id -> Text,
        updated_at -> BigInt,
    }
}

diesel::table! {
    settings (id) {
        id -> Integer,
        config -> Text,
        configured -> Bool,
    }
}
