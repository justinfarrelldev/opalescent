//! Scoped dispatch cannot be saved or acquire a second concurrent reader.
use super::{accepted, check};

pub(super) fn connections() {
    let each = include_str!("../../../../../test-projects/async-tcp-each/src/main.op");
    accepted(each);
    let dispatch = "for_each_concurrent(listener.connections, 2, echo)";
    let direct = format!("propagate await {dispatch}");
    accepted(&each.replace(
        &direct,
        &format!("let clients = start propagate {dispatch}\n    await clients"),
    ));
    let launch = format!("let clients = start propagate {dispatch}\n        await clients");
    let branch = format!("if true:\n        {launch}\n    else:\n        {direct}");
    accepted(&each.replace(&direct, &branch));
    accepted(&each.replace(
        &direct,
        &format!("if true:\n        {launch}\n        return void\n    {direct}"),
    ));
    let repeated =
        format!("let mutable run = true\n    while run:\n        run = false\n        {launch}");
    accepted(&each.replace(&direct, &repeated));
    for edge in ["", "\n        continue", "\n        break"] {
        let source = each.replace(&direct, &format!("{repeated}{edge}\n    {direct}"));
        let failure = check(&source).expect_err("a dispatch claim must survive loop exit");
        assert!(failure.contains("exclusive reader"), "{failure}");
    }
    // A break can occur on a later trip, even if the break arm itself
    // acquired nothing. A return, in contrast, cannot reach another trip.
    let trips = format!(
        "let mutable run = true\n    while true:\n        if not run:\n            break\n        run = false\n        {launch}\n        continue"
    );
    accepted(&each.replace(&direct, &trips));
    let after = each.replace(&direct, &format!("{trips}\n    {direct}"));
    let failure = check(&after).expect_err("continue reaches a later break");
    assert!(failure.contains("exclusive reader"), "{failure}");
    accepted(&each.replace(
        &direct,
        &format!("{repeated}\n        return void\n    {direct}"),
    ));
    for dead in ["continue", "break", "if true:\n            continue"] {
        for exit in [
            "return void",
            "if run:\n            return void\n        else:\n            return void",
        ] {
            let body = format!("{repeated}\n        {exit}\n        {dead}\n    {direct}");
            accepted(&each.replace(&direct, &body));
        }
    }
    let dead_error = each.replace(
        &direct,
        &format!("{repeated}\n        return void\n        let bad = missing_symbol\n    {direct}"),
    );
    let diagnostic = check(&dead_error).expect_err("dead statements still require type checking");
    assert!(diagnostic.contains("missing_symbol"), "{diagnostic}");
    for invalid in [
        format!("{branch}\n    {direct}"),
        format!("if true:\n        {launch}\n    {direct}"),
        format!("let pending = {dispatch}\n    propagate await pending"),
        format!("let clients = start propagate {dispatch}\n    {direct}\n    await clients"),
        format!(
            "let clients = start propagate {dispatch}\n    for await other in propagate listener.connections:\n        break\n    await clients"
        ),
    ] {
        check(&each.replace(&direct, &invalid)).expect_err("exclusive dispatch must stay scoped");
    }
}
