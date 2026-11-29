//! Answers to an agent's question: the owner's text, fitted to the form's one field or parsed for several.

use acp::wire::Form;
use serde_json::{Value, json};

fn form(properties: Value) -> Form {
    serde_json::from_value(json!({ "properties": properties })).unwrap()
}

fn content(form: &Form, text: &str) -> Value {
    let accepted = form.fill(text).unwrap();
    assert_eq!(accepted["action"], "accept");
    accepted["content"].clone()
}

#[test]
fn one_field_takes_the_text_as_its_type() {
    let city = form(json!({"city": {"type": "string"}}));
    assert_eq!(content(&city, "  Tokyo "), json!({"city": "Tokyo"}));
    let sure = form(json!({"ok": {"type": "boolean"}}));
    assert_eq!(content(&sure, "Yes"), json!({"ok": true}));
    assert_eq!(content(&sure, "no"), json!({"ok": false}));
    assert!(sure.fill("maybe").unwrap_err().contains("yes or no"));
    let count = form(json!({"n": {"type": "integer"}}));
    assert_eq!(content(&count, "3"), json!({"n": 3}));
    assert!(count.fill("three").unwrap_err().contains("a number"));
}

#[test]
fn an_option_is_named_by_its_value_or_its_title() {
    let size = form(json!({"size": {"type": "string", "enum": ["small", "large"]}}));
    assert_eq!(content(&size, "LARGE"), json!({"size": "large"}));
    assert_eq!(
        content(&size, "medium"),
        json!({"size": "medium"}),
        "anything else is kept"
    );
    let seats = form(json!({"seats": {"type": "array", "items": {
        "anyOf": [{"const": "w", "title": "Window"}, {"const": "a", "title": "Aisle"}]}}}));
    assert_eq!(
        content(&seats, "window, aisle,"),
        json!({"seats": ["w", "a"]})
    );
}

#[test]
fn several_fields_take_a_json_object() {
    let trip = form(json!({"from": {"type": "string"}, "to": {"type": "string"}}));
    let object = json!({"from": "PVG", "to": "HND"});
    assert_eq!(content(&trip, &object.to_string()), object);
    let error = trip.fill("from PVG to HND").unwrap_err();
    assert!(error.contains("from, to"), "{error}");
    assert_eq!(
        content(&form(json!({})), "sure"),
        json!({}),
        "an empty form is just a yes"
    );
}

#[test]
fn declining_is_its_own_answer() {
    assert_eq!(Form::decline(), json!({"action": "decline"}));
}
