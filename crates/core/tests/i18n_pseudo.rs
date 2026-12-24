//! The pseudo-language as a running program sees it. One test in its own
//! binary, because the language is shared by the whole process.

#![cfg(debug_assertions)] // The pseudo-language is only in debug builds.

use clipmonger_core::i18n;

#[test]
fn format_symbols_are_not_prose() {
    i18n::apply(Some(i18n::PSEUDO), None);
    assert_ne!(i18n::lookup("config.apply", "Apply"), "Apply");
    // A number would otherwise read "1[. ~~~]5".
    assert_eq!(i18n::lookup("format.decimal_point", "."), ".");
}
