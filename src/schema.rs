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
    personal_115 (server, user_id) {
        server -> Text,
        user_id -> Text,
        cookie -> Text,
        cid -> Text,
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
