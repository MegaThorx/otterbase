//! The built-in functions of MySQL and MariaDB. No catalog has them all.

/// Those that only work something out, sorted. A call of one can be made at any
/// time and as often as anybody likes.
#[rustfmt::skip]
const HARMLESS: &[&str] = &[
    "abs", "acos", "add_months", "adddate", "addtime", "aes_decrypt", "aes_encrypt",
    "any_value", "area", "asbinary", "ascii", "asin", "astext", "aswkb", "aswkt", "atan",
    "atan2", "avg", "bin", "bin_to_uuid", "binlog_gtid_pos", "bit_and", "bit_count",
    "bit_length", "bit_or", "bit_xor", "buffer", "cast", "ceil", "ceiling", "centroid", "char",
    "char_length", "character_length", "charset", "chr", "coalesce", "coercibility",
    "collation", "column_add", "column_check", "column_create", "column_delete",
    "column_exists", "column_get", "column_json", "column_list", "compress", "concat",
    "concat_ws", "connection_id", "contains", "conv", "convert", "convert_tz", "convexhull",
    "cos", "cot", "count", "crc32", "crc32c", "crosses", "cume_dist", "curdate", "current_date",
    "current_role", "current_time", "current_timestamp", "current_user", "curtime", "database",
    "date", "date_add", "date_format", "date_sub", "datediff", "day", "dayname", "dayofmonth",
    "dayofweek", "dayofyear", "decode", "decode_histogram", "decode_oracle", "default", "degrees",
    "dense_rank", "des_decrypt", "des_encrypt", "dimension", "disjoint", "distance", "elt",
    "encode", "endpoint", "envelope", "equals", "exp", "export_set", "exteriorring", "extract",
    "extractvalue", "field", "find_in_set", "first_value", "floor", "format", "format_bytes",
    "format_pico_time", "found_rows", "from_base64", "from_days", "from_unixtime",
    "from_vector", "geomcollection", "geomcollfromtext", "geomcollfromwkb",
    "geometrycollection", "geometrycollectionfromtext", "geometryfromtext", "geometryfromwkb",
    "geometryn", "geometrytype", "geomfromtext", "geomfromwkb", "get_format", "glength",
    "greatest", "group_concat", "grouping", "gtid_subset", "gtid_subtract", "hex", "hour",
    "icu_version", "if", "ifnull", "inet6_aton", "inet6_ntoa", "inet_aton", "inet_ntoa", "insert",
    "instr", "interiorringn", "intersects", "interval", "is_free_lock", "is_ipv4",
    "is_ipv4_compat", "is_ipv4_mapped", "is_ipv6", "is_used_lock", "is_uuid", "isclosed",
    "isempty", "isnull", "isring", "issimple", "json_array", "json_array_append",
    "json_array_insert", "json_array_intersect", "json_arrayagg", "json_compact",
    "json_contains", "json_contains_path", "json_depth", "json_detailed", "json_equals",
    "json_exists", "json_extract", "json_insert", "json_key_value", "json_keys", "json_length",
    "json_loose", "json_merge", "json_merge_patch", "json_merge_preserve", "json_normalize",
    "json_object", "json_object_filter_keys", "json_object_to_array", "json_objectagg",
    "json_overlaps", "json_pretty", "json_query", "json_quote", "json_remove", "json_replace",
    "json_schema_valid", "json_schema_validation_report", "json_search", "json_set",
    "json_storage_free", "json_storage_size", "json_table", "json_type", "json_unquote",
    "json_valid", "json_value", "lag", "last_day", "last_value", "lcase", "lead", "least",
    "left", "length", "lengthb", "linefromtext", "linefromwkb", "linestring",
    "linestringfromtext", "ln", "localtime", "localtimestamp", "locate", "log", "log10", "log2",
    "lower", "lpad", "lpad_oracle", "ltrim", "ltrim_oracle", "make_set", "makedate", "maketime",
    "max", "mbrcontains", "mbrcoveredby", "mbrcovers", "mbrdisjoint", "mbrequal", "mbrequals",
    "mbrintersects", "mbroverlaps", "mbrtouches", "mbrwithin", "md5", "median", "microsecond",
    "mid", "min", "minute", "mlinefromtext", "mod", "month", "monthname", "mpointfromtext",
    "mpolyfromtext", "multilinestring", "multilinestringfromtext", "multipoint",
    "multipointfromtext", "multipolygon", "multipolygonfromtext", "name_const",
    "natural_sort_key", "now", "nth_value", "ntile", "nullif", "numgeometries",
    "numinteriorrings", "numpoints", "nvl", "nvl2", "oct", "octet_length", "old_password",
    "ord", "overlaps", "password", "percent_rank", "percentile_cont", "percentile_disc",
    "period_add", "period_diff", "pi", "point", "pointfromtext", "pointfromwkb", "pointn",
    "polyfromtext", "polyfromwkb", "polygon", "polygonfromtext", "position", "pow", "power",
    "quarter", "quote", "radians", "rand", "random_bytes", "rank", "regexp_instr",
    "regexp_like", "regexp_replace", "regexp_substr", "repeat", "replace", "replace_oracle",
    "reverse", "right", "roles_graphml", "round", "row", "row_count", "row_number", "rownum",
    "rpad", "rpad_oracle", "rtrim", "rtrim_oracle", "schema", "sec_to_time", "second",
    "session_user", "sformat", "sha", "sha1", "sha2", "sign", "sin", "soundex", "space", "sqrt",
    "srid", "st_area", "st_asbinary", "st_asgeojson", "st_astext", "st_aswkb", "st_aswkt",
    "st_boundary", "st_buffer", "st_buffer_strategy", "st_centroid", "st_collect",
    "st_contains", "st_convexhull", "st_crosses", "st_difference", "st_dimension",
    "st_disjoint", "st_distance", "st_distance_sphere", "st_endpoint", "st_envelope",
    "st_equals", "st_exteriorring", "st_frechetdistance", "st_geohash", "st_geomcollfromtext",
    "st_geomcollfromwkb", "st_geometrycollectionfromtext", "st_geometryfromtext",
    "st_geometryn", "st_geometrytype", "st_geomfromgeojson", "st_geomfromtext",
    "st_geomfromwkb", "st_hausdorffdistance", "st_interiorringn", "st_intersection",
    "st_intersects", "st_isclosed", "st_isempty", "st_isring", "st_issimple", "st_isvalid",
    "st_latfromgeohash", "st_latitude", "st_length", "st_linefromtext", "st_linefromwkb",
    "st_lineinterpolatepoint", "st_lineinterpolatepoints", "st_longfromgeohash", "st_longitude",
    "st_makeenvelope", "st_mlinefromtext", "st_mlinefromwkb", "st_mpointfromtext",
    "st_mpointfromwkb", "st_mpolyfromtext", "st_mpolyfromwkb", "st_numgeometries",
    "st_numinteriorrings", "st_numpoints", "st_overlaps", "st_pointatdistance",
    "st_pointfromgeohash", "st_pointfromtext", "st_pointfromwkb", "st_pointn",
    "st_pointonsurface", "st_polyfromtext", "st_polyfromwkb", "st_relate", "st_simplify",
    "st_srid", "st_startpoint", "st_swapxy", "st_symdifference", "st_touches", "st_transform",
    "st_union", "st_validate", "st_within", "st_x", "st_y", "startpoint", "statement_digest",
    "statement_digest_text", "std", "stddev", "stddev_pop", "stddev_samp", "str_to_date",
    "strcmp", "string_to_vector", "subdate", "substr", "substr_oracle", "substring",
    "substring_index", "subtime", "sum", "sys_guid", "sysdate", "system_user", "tan", "time",
    "time_format", "time_to_sec", "timediff", "timestamp", "timestampadd", "timestampdiff",
    "to_base64", "to_char", "to_date", "to_days", "to_number", "to_seconds", "to_vector",
    "touches", "trim", "trim_oracle", "trunc", "truncate", "ucase", "uncompress",
    "uncompressed_length", "unhex", "unix_timestamp", "updatexml", "upper", "user", "utc_date",
    "utc_time", "utc_timestamp", "uuid", "uuid_short", "uuid_to_bin", "uuid_v4", "uuid_v7",
    "values", "var_pop", "var_samp", "variance", "vec_distance", "vec_distance_cosine",
    "vec_distance_euclidean", "vec_fromtext", "vec_totext", "vector_dim", "vector_distance",
    "vector_to_string", "version", "week", "weekday", "weekofyear", "weight_string", "within",
    "wsrep_last_seen_gtid", "wsrep_last_written_gtid", "x", "y", "year", "yearweek",
];

/// Those that wait, count, lock, or read files, sorted.
#[rustfmt::skip]
const OTHERS: &[&str] = &[
    "benchmark", "encrypt", "get_lock", "kdf", "last_insert_id", "lastval", "load_file",
    "master_gtid_wait", "master_pos_wait", "nextval", "ps_current_thread_id", "ps_thread_id",
    "release_all_locks", "release_lock", "setval", "sleep", "source_pos_wait",
    "validate_password_strength", "wait_for_executed_gtid_set", "wsrep_sync_wait_upto_gtid",
];

/// `name` is in lower case.
pub(super) fn is_harmless(name: &str) -> bool {
    HARMLESS.binary_search(&name).is_ok()
}

/// Whether MySQL or MariaDB has it. `name` is in lower case.
pub(super) fn is_built_in(name: &str) -> bool {
    is_harmless(name) || OTHERS.binary_search(&name).is_ok()
}

pub(super) fn all() -> Vec<&'static str> {
    HARMLESS.iter().chain(OTHERS).copied().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn are_sorted() {
        assert!(HARMLESS.is_sorted() && OTHERS.is_sorted());
        assert!(is_harmless("round") && !is_harmless("sleep") && is_built_in("sleep"));
    }
}
