use kouetsu::renderer::render_with_line_numbers;

#[test]
fn golden_basic() {
    let src = include_str!("fixtures/basic.md");
    let html = render_with_line_numbers(src);
    insta::assert_snapshot!(html);
}

#[test]
fn golden_codeblock() {
    let src = include_str!("fixtures/codeblock.md");
    let html = render_with_line_numbers(src);
    insta::assert_snapshot!(html);
}

#[test]
fn golden_mermaid() {
    let src = include_str!("fixtures/mermaid.md");
    let html = render_with_line_numbers(src);
    insta::assert_snapshot!(html);
}

#[test]
fn golden_table_tasklist() {
    let src = include_str!("fixtures/table_tasklist.md");
    let html = render_with_line_numbers(src);
    insta::assert_snapshot!(html);
}
