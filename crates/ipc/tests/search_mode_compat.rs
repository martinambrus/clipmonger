use clipmonger_core::search_matcher::SearchMode;
use clipmonger_ipc::proto::methods::HistoryCompactParams;
use serde_json::json;

#[test]
fn fix1_default_search_mode_is_omitted_for_old_daemons() {
    let old = json!({"owner":1,"generation":2,"query":"abc","cursor":null,"byte_budget":65536,"candidate_budget":32,"row_budget":50,"pinned_first":false});
    let mut params: HistoryCompactParams = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(&params).unwrap(), old);
    params.search_mode = SearchMode::Regex;
    assert_eq!(
        serde_json::to_value(&params).unwrap()["search_mode"],
        "regex"
    );
}
