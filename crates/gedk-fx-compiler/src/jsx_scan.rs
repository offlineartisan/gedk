//! Finds JSX in a parsed module for the `jsx-deprecated` warning.

use oxc_ast::ast::{Argument, CallExpression, Expression, JSXElement, JSXFragment, Program};
use oxc_ast_visit::{Visit, walk};
use oxc_span::Span;

/// The outermost JSX expressions of a module, without the `<Root ... />` argument of a
/// `createPlugin(...)` call, which gets its own warning.
pub(crate) fn panel_jsx_spans(program: &Program<'_>) -> Vec<Span> {
    let mut finder = JsxFinder { spans: Vec::new() };
    finder.visit_program(program);
    finder.spans
}

struct JsxFinder {
    spans: Vec<Span>,
}

impl<'a> Visit<'a> for JsxFinder {
    fn visit_jsx_element(&mut self, el: &JSXElement<'a>) {
        self.spans.push(el.span);
    }

    fn visit_jsx_fragment(&mut self, frag: &JSXFragment<'a>) {
        self.spans.push(frag.span);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        let is_create_plugin =
            matches!(&call.callee, Expression::Identifier(id) if id.name == "createPlugin");
        if !is_create_plugin {
            walk::walk_call_expression(self, call);
            return;
        }
        for (i, arg) in call.arguments.iter().enumerate() {
            if i == 0 && matches!(arg, Argument::JSXElement(_)) {
                continue;
            }
            self.visit_argument(arg);
        }
    }
}
