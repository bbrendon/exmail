//! What ASP.NET adds to a page for a browser it treats as uplevel: the submit statements of the form
//! (`WebForm_OnSubmit`), the postback script, the validators of the control panel with their client scripts, and the
//! hidden fields in `aspNetHidden` blocks. Lab captures with and without a browser's User-Agent; see
//! `analysis/119-ecp-uplevel-trace.md`.

use super::engine::{Ctl, Res, unsupported};
use super::render::Ctx;

/// One validator rendered on the page: its `ClientID` and expando attributes, already quoted.
pub struct Validator {
    id: String,
    expando: Vec<(&'static str, String)>,
}

/// `Util.QuoteJScriptString`.
fn quote(v: &str) -> String {
    let mut o = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '\r' => o.push_str("\\r"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '"' => o.push_str("\\\""),
            '\'' => o.push_str("\\'"),
            '\\' => o.push_str("\\\\"),
            c => o.push(c),
        }
    }
    o
}

/// `ThemeResource.BlankHtmlPath`.
pub(super) fn blank_htm(cx: &Ctx) -> String {
    format!("/ecp/{}/scripts/blank.htm", cx.env.build)
}

impl Ctx<'_> {
    pub(super) fn ellipsis(&mut self) {
        if !self.browser.firefox && !(self.browser.safari && self.env.is_rtl()) {
            self.w.add_style("text-overflow", "ellipsis");
        }
    }

    pub(super) fn text_area_handlers(&mut self) {
        let firefox = self.browser.firefox;
        let keys = self.browser.is_ie() || self.browser.safari;
        if keys || !firefox {
            self.w.add_attr("onkeydown", "return TextAreaUtil.TextAreaOnKeyDownEvent(this);");
            self.w.add_attr("onpaste", "TextAreaUtil.TextAreaOnPasteEvent(this);");
        }
        if !keys {
            self.w.add_attr("oninput", "TextAreaUtil.TextAreaOnInputEvent(this);");
        }
        self.w.add_attr("onmouseover", "TextAreaUtil.TextAreaOnMouseOverEvent(this);");
    }

    /// `ClientScriptManager.RegisterOnSubmitStatement`: one statement per key; `early` ones were registered before the
    /// page's `SuppressSubmit` (controls that build their children when the page is initialised).
    pub fn on_submit(&mut self, early: bool, key: &str, statement: &str) {
        if self.submit.iter().any(|(_, k, _)| k == key) {
            return;
        }
        let mut s = statement.to_owned();
        if !s.trim_end().ends_with(';') {
            let n = s.trim_end().len();
            s.insert(n, ';');
        }
        self.submit.push((early, key.to_owned(), s));
    }

    /// `TextBoxWatermarkExtender.OnLoad` (AjaxControlToolkit): the key is the extender's `ID`, the statement names its behavior.
    pub fn watermark_submit(&mut self, early: bool, id: &str, behavior: &str) {
        self.on_submit(early, &format!("{id}_onSubmit"), &format!("var o = $find('{behavior}'); if(o) {{ o._onSubmit(); }}"));
    }
}

const RANGE: &str = "ecp:ecprangevalidator";

/// `BaseValidator.Render` through the control panel's `BaseValidatorAdapter` (`Display=Dynamic`, no text, `TypeId` and
/// `EcpErrorMessage`). A downlevel browser gets nothing (`BaseValidator.DetermineRenderUplevel`).
pub fn validator(cx: &mut Ctx, c: &Ctl, tag: &str) -> Res<()> {
    if !cx.browser.uplevel {
        return Ok(());
    }
    let Some(target) = c.attr("ControlToValidate") else {
        return unsupported(format!("{tag} without a control to validate"));
    };
    let scope = c.cid.strip_suffix(c.id.as_deref().unwrap_or("\u{0}")).unwrap_or("");
    let mut expando: Vec<(&'static str, String)> = vec![("controltovalidate", quote(&format!("{scope}{target}"))), ("display", "Dynamic".to_owned())];
    let (type_id, message) = match tag {
        "ecp:ecprequiredfieldvalidator" => {
            expando.push(("evaluationfunction", "RequiredFieldValidatorEvaluateIsValid".to_owned()));
            expando.push(("initialvalue", quote(c.attr("InitialValue").unwrap_or(""))));
            ("ReqFld", cx.env.string("Strings", "RequiredFieldValidatorErrorMessage")?)
        }
        RANGE => {
            let (min, max) = (c.attr("MinimumValue").unwrap_or(""), c.attr("MaximumValue").unwrap_or(""));
            match c.attr("Type") {
                None | Some("String") => {}
                Some("Integer") => expando.push(("type", "Integer".to_owned())),
                // `decimalchar` and the date formats depend on the culture; no page served uses them
                Some(t) => return unsupported(format!("range validator of type {t}")),
            }
            expando.push(("evaluationfunction", "RangeValidatorEvaluateIsValid".to_owned()));
            expando.push(("maximumvalue", quote(max)));
            expando.push(("minimumvalue", quote(min)));
            ("Range", cx.env.string("Strings", "RangeValidatorErrorMessage")?.replace("{0}", min).replace("{1}", max))
        }
        _ => {
            let (type_id, expression, message) = if tag == "ecp:ecpaliasvalidator" {
                (
                    "Alias",
                    r"^[!#%&'=`~\$\*\+\-\/\?\^\{\|\}a-zA-Z0-9_\u00A1-\u00FF]+(\.[!#%&'=`~\$\*\+\-\/\?\^\{\|\}a-zA-Z0-9_\u00A1-\u00FF]+)*$",
                    "RegexValidatorErrorMessage",
                )
            } else {
                ("Trlspc", r"^[^\s]+(.*[^\s]+)?$", "NoLeadingOrTrailingSpacesValidatorMessage")
            };
            expando.push(("evaluationfunction", "RegularExpressionValidatorEvaluateIsValid".to_owned()));
            expando.push(("validationexpression", quote(expression)));
            (type_id, cx.env.string("Strings", message)?)
        }
    };
    cx.w.add_attr("id", &c.cid);
    cx.w.add_attr("TypeId", type_id);
    cx.w.add_attr("EcpErrorMessage", &message);
    cx.w.add_style("display", "none");
    cx.w.render_begin_tag("span");
    cx.w.render_end_tag();
    cx.validators.push(Validator { id: c.cid.clone(), expando });
    // `BaseValidator.RegisterValidatorCommonScript`
    cx.on_submit(false, "ValidatorOnSubmit", "if (typeof(ValidatorOnSubmit) == \"function\" && ValidatorOnSubmit() == false) return false;");
    Ok(())
}

/// `Page.RenderPostBackScript` with the form reference of the page adapter.
pub const POST_BACK: &str = "\r\n<script type=\"text/javascript\">\r\n//<![CDATA[\r\nvar theForm = document.forms['aspnetForm'];\r\nfunction __doPostBack(eventTarget, eventArgument) {\r\n    if (!theForm.onsubmit || (theForm.onsubmit() != false)) {\r\n        theForm.__EVENTTARGET.value = eventTarget;\r\n        theForm.__EVENTARGUMENT.value = eventArgument;\r\n        theForm.submit();\r\n    }\r\n}\r\n//]]>\r\n</script>\r\n\r\n";

/// The startup script `BaseValidator` registers.
pub const VALIDATOR_STARTUP: &str = "\r\nvar Page_ValidationActive = false;\r\nif (typeof(ValidatorOnLoad) == \"function\") {\r\n    ValidatorOnLoad();\r\n}\r\n\r\nfunction ValidatorOnSubmit() {\r\n    if (Page_ValidationActive) {\r\n        return ValidatorCommonOnSubmit();\r\n    }\r\n    else {\r\n        return true;\r\n    }\r\n}\r\n        ";

/// `ClientScriptManager.RenderClientScriptBlocks`: the function `onsubmit` of the form calls.
pub fn on_submit_script(statements: &[(bool, String, String)], content_page: bool) -> Option<String> {
    let mut body = String::new();
    for (_, _, s) in statements.iter().filter(|(early, _, _)| *early) {
        body.push_str(s);
    }
    if content_page {
        body.push_str("return false;\r\n");
    }
    for (_, _, s) in statements.iter().filter(|(early, _, _)| !*early) {
        body.push_str(s);
    }
    (!body.is_empty()).then(|| format!("\r\n<script type=\"text/javascript\">\r\n//<![CDATA[\r\nfunction WebForm_OnSubmit() {{\r\n{body}\r\nreturn true;\r\n}}\r\n//]]>\r\n</script>\r\n"))
}

/// `Page.EndFormRender`: the validator array and expando attributes, then `WebForms.js` when a button posts back with options.
pub fn form_end(validators: &[Validator], web_forms: Option<&str>) -> String {
    let mut s = String::new();
    if !validators.is_empty() {
        let ids = validators.iter().map(|v| format!("document.getElementById(\"{}\")", v.id)).collect::<Vec<_>>().join(", ");
        s.push_str(&format!("\r\n<script type=\"text/javascript\">\r\n//<![CDATA[\r\nvar Page_Validators =  new Array({ids});\r\n//]]>\r\n</script>\r\n"));
        s.push_str("\r\n<script type=\"text/javascript\">\r\n//<![CDATA[\r\n");
        for v in validators {
            let id = &v.id;
            s.push_str(&format!("var {id} = document.all ? document.all[\"{id}\"] : document.getElementById(\"{id}\");\r\n"));
            for (k, value) in &v.expando {
                s.push_str(&format!("{id}.{k} = \"{value}\";\r\n"));
            }
        }
        s.push_str("//]]>\r\n</script>\r\n");
    }
    if let Some(src) = web_forms {
        s.push_str(&format!("\r\n<script src=\"{src}\" type=\"text/javascript\"></script>\r\n"));
    }
    s
}

/// `RepeatInfo` of a `CheckBoxList`/`RadioButtonList`, vertical: a table with one row per item, or, for a browser without table
/// support (`HttpBrowserCapabilities.Tables` false), a `span` with `br` between the items. The list's attributes are added
/// before `open`.
pub fn list_open(cx: &mut Ctx) {
    let tag = if cx.browser.uplevel { "table" } else { "span" };
    cx.w.render_begin_tag(tag);
}

pub fn item_open(cx: &mut Ctx, index: usize) {
    if cx.browser.uplevel {
        cx.w.render_begin_tag("tr");
        cx.w.render_begin_tag("td");
    } else if index > 0 {
        cx.w.write("<br />");
    }
}

pub fn item_close(cx: &mut Ctx) {
    if cx.browser.uplevel {
        cx.w.render_end_tag();
        cx.w.render_end_tag();
    }
}
