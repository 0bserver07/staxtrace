//! The tools a script calls.
//!
//! Codex runs most of its tools from a few lines of JavaScript, such as
//! `const r = await tools.exec_command({cmd: "ls", workdir: "/a"}); text(r)`. The
//! script is read here, not run: what isn't written out in it, like the variable
//! of a loop, stays in the form `${name}`.

use std::cell::Cell;

use serde_json::{Map, Value};

/// How deep values and variables may be nested.
const DEPTH: usize = 24;

/// How many variables are looked up for one script.
const LOOKUPS: usize = 500;

/// The most that is kept of an expression that isn't written out.
const EXPRESSION: usize = 200;

/// A call `tools.<name>(<given>)`.
#[derive(Debug, PartialEq)]
pub(super) struct Call<'a> {
    pub(super) name: &'a str,
    pub(super) given: Value,
}

/// The calls of tools in `script`, in the order they are written.
pub(super) fn calls(script: &str) -> Vec<Call<'_>> {
    let lookups = Cell::new(LOOKUPS);
    let mut text = Text {
        script,
        at: 0,
        depth: 0,
        lookups: &lookups,
    };
    let mut found = Vec::new();
    while text.next().is_some() {
        text.code(&mut found);
        // A bracket that closes nothing.
        text.at += 1;
    }
    found
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// A script, read from `at` on.
struct Text<'a, 'l> {
    script: &'a str,
    at: usize,
    depth: usize,
    lookups: &'l Cell<usize>,
}

impl<'a> Text<'a, '_> {
    fn rest(&self) -> &'a str {
        &self.script[self.at..]
    }

    fn next(&self) -> Option<u8> {
        self.script.as_bytes().get(self.at).copied()
    }

    /// Go past `word` if it is next.
    fn eat(&mut self, word: &str) -> bool {
        let is_next = self.rest().starts_with(word);
        if is_next {
            self.at += word.len();
        }
        is_next
    }

    /// Go past everything `is_part` of something, and return it.
    fn take(&mut self, is_part: impl Fn(char) -> bool) -> &'a str {
        let rest = self.rest();
        let taken = &rest[..rest.find(|c| !is_part(c)).unwrap_or(rest.len())];
        self.at += taken.len();
        taken
    }

    fn name(&mut self) -> &'a str {
        self.take(is_name)
    }

    /// Go past blanks and comments.
    fn space(&mut self) {
        loop {
            self.take(char::is_whitespace);
            if self.rest().starts_with("//") {
                self.take(|c| c != '\n');
            } else if self.eat("/*") {
                let end = self.rest().find("*/").map(|end| end + 2);
                self.at += end.unwrap_or(self.rest().len());
            } else {
                return;
            }
        }
    }

    /// Go through the script to the bracket that closes the part this is in, and
    /// note the calls. What looks like one in a string is text: a patch, say.
    fn code(&mut self, found: &mut Vec<Call<'a>>) {
        let mut open = 0_usize;
        // Whether a value ended just before, so that a `/` divides it.
        let mut is_value = false;
        loop {
            self.space();
            let Some(c) = self.next() else { return };
            let from = self.at;
            let was_value = std::mem::replace(&mut is_value, true);
            match c {
                b'"' | b'\'' if self.string().is_some() => continue,
                b'`' if self.code_in_template(found) => continue,
                b'/' if !was_value && self.pattern() => continue,
                b'(' | b'[' | b'{' => {
                    open += 1;
                    is_value = false;
                }
                b')' | b']' | b'}' if open == 0 => return,
                b')' | b']' | b'}' => open -= 1,
                b'.' => {
                    // The name of something's part, like `tools` in `my.tools`.
                    self.at += 1;
                    self.space();
                    self.name();
                    continue;
                }
                _ => {
                    self.at = from;
                    let name = self.name();
                    if name == "tools" {
                        self.call(found);
                    }
                    is_value = !matches!(name, "" | "return" | "await" | "typeof" | "of" | "in");
                    if !name.is_empty() {
                        continue;
                    }
                }
            }
            self.at = from;
            self.take_one();
        }
    }

    /// Note the call that begins after `tools`, if one does, and go to what it is
    /// given: there can be calls in that too.
    fn call(&mut self, found: &mut Vec<Call<'a>>) {
        if !self.eat(".") {
            return;
        }
        let name = self.name();
        self.space();
        if name.is_empty() || self.next() != Some(b'(') {
            return;
        }
        let mut inside = Text {
            at: self.at + 1,
            ..*self
        };
        inside.space();
        let given = if inside.next() == Some(b')') {
            Value::Null
        } else {
            inside.value()
        };
        found.push(Call { name, given });
    }

    /// Go past a `` `…` `` and note the calls in its `${…}`.
    fn code_in_template(&mut self, found: &mut Vec<Call<'a>>) -> bool {
        let noted = found.len();
        self.at += 1;
        while let Some(c) = self.next() {
            match c {
                b'`' => {
                    self.at += 1;
                    return true;
                }
                b'$' if self.depth < DEPTH && self.eat("${") => {
                    self.depth += 1;
                    self.code(found);
                    self.depth -= 1;
                    self.eat("}");
                }
                b'\\' => {
                    self.at += 1;
                    self.take_one();
                }
                _ => self.take_one(),
            }
        }
        // It has no end, so it was no beginning.
        found.truncate(noted);
        false
    }

    /// Go past a pattern to search for, like `/["']/g`.
    fn pattern(&mut self) -> bool {
        self.at += 1;
        let mut in_class = false;
        while let Some(c) = self.next() {
            match c {
                b'\n' => return false,
                b'\\' => self.at += 1,
                b'[' => in_class = true,
                b']' => in_class = false,
                b'/' if !in_class => {
                    self.at += 1;
                    self.name();
                    return true;
                }
                _ => {}
            }
            self.take_one();
        }
        false
    }

    fn take_one(&mut self) {
        self.at += self.rest().chars().next().map_or(0, char::len_utf8);
    }

    /// The expression here, which ends at a `,`, a `;` or a closing bracket.
    fn value(&mut self) -> Value {
        self.space();
        let from = self.at;
        if let Some(value) = self.sum() {
            return value;
        }
        self.at = from;
        self.skip();
        placeholder(self.script[from..self.at].trim_end())
    }

    /// Values with a `+` between them, if this is all the expression has.
    fn sum(&mut self) -> Option<Value> {
        self.depth += 1;
        let mut sum = (self.depth < DEPTH).then(|| self.part()).flatten();
        while let Some(so_far) = sum {
            self.space();
            if self.eat("+") {
                self.space();
                sum = self
                    .part()
                    .map(|more| (written(&so_far) + &written(&more)).into());
                continue;
            }
            let goes_on = self.next().is_some_and(|c| b".?([`*/-%<>=&|!".contains(&c));
            sum = (!goes_on).then_some(so_far);
            break;
        }
        self.depth -= 1;
        sum
    }

    /// One value: written out, or the variable that has it.
    fn part(&mut self) -> Option<Value> {
        let value = match self.next()? {
            b'"' | b'\'' => self.string()?.into(),
            b'`' => self.template(false)?.into(),
            b'{' => self.object()?,
            b'[' => self.array()?,
            b'-' | b'0'..=b'9' => {
                serde_json::from_str(self.take(|c| "+-.eE".contains(c) || c.is_ascii_digit()))
                    .ok()?
            }
            _ if self.eat("String.raw") => self.template(true)?.into(),
            _ => {
                let name = self.name();
                match name {
                    "true" => true.into(),
                    "false" => false.into(),
                    "null" | "undefined" => Value::Null,
                    "" | "await" | "async" | "new" | "function" | "typeof" => return None,
                    _ => self.variable(name),
                }
            }
        };
        self.space();
        if let Value::Array(lines) = &value
            && self.eat(".join(")
        {
            self.space();
            let between = if self.next() == Some(b')') {
                ",".to_owned()
            } else {
                written(&self.value())
            };
            self.space();
            let lines: Vec<String> = lines.iter().map(written).collect();
            return self.eat(")").then(|| lines.join(&between).into());
        }
        while self.eat(".trim()") || self.eat(".trimEnd()") || self.eat(".trimStart()") {
            self.space();
        }
        Some(value)
    }

    /// What the variable `name` was declared as before this, if that is written out.
    fn variable(&self, name: &str) -> Value {
        let left = self.lookups.get();
        self.lookups.set(left.saturating_sub(1));
        let before = &self.script[..self.at];
        for (at, _) in before.rmatch_indices(name) {
            let declared = ["const ", "let ", "var "];
            if left == 0 || !declared.iter().any(|word| before[..at].ends_with(word)) {
                continue;
            }
            let mut text = Text {
                at: at + name.len(),
                ..*self
            };
            text.space();
            if text.eat("=") {
                text.space();
                return text.sum().unwrap_or_else(|| placeholder(name));
            }
        }
        placeholder(name)
    }

    /// `"…"` or `'…'`.
    fn string(&mut self) -> Option<String> {
        let quote = self.next()?;
        self.at += 1;
        let mut text = Units::default();
        loop {
            match self.next()? {
                c if c == quote => break,
                b'\\' => self.escape(&mut text)?,
                b'\n' => return None,
                _ => self.letter(&mut text)?,
            }
        }
        self.at += 1;
        Some(text.finish())
    }

    /// `` `…` ``, with the variables in it that are written out. In a `raw` one a
    /// backslash is a backslash.
    fn template(&mut self, raw: bool) -> Option<String> {
        if !self.eat("`") {
            return None;
        }
        let mut text = Units::default();
        loop {
            if self.eat("`") {
                return Some(text.finish());
            }
            if self.eat("${") {
                let from = self.at;
                self.space();
                let value = self.sum().filter(|_| self.next() == Some(b'}'));
                let value = value.unwrap_or_else(|| {
                    self.at = from;
                    self.skip();
                    placeholder(self.script[from..self.at].trim())
                });
                text.add(&written(&value));
                if !self.eat("}") {
                    return None;
                }
                continue;
            }
            match self.next()? {
                b'\\' if raw => {
                    // Before a backtick too, which it keeps from ending this.
                    self.letter(&mut text)?;
                    self.letter(&mut text)?;
                }
                b'\\' => self.escape(&mut text)?,
                _ => self.letter(&mut text)?,
            }
        }
    }

    fn letter(&mut self, text: &mut Units) -> Option<()> {
        let letter = self.rest().chars().next()?;
        self.at += letter.len_utf8();
        text.push(letter);
        Some(())
    }

    /// A backslash and what it stands for with what follows.
    fn escape(&mut self, text: &mut Units) -> Option<()> {
        self.at += 1;
        let kind = self.rest().chars().next()?;
        self.at += kind.len_utf8();
        let digits = match kind {
            'n' => return text.put('\n'),
            't' => return text.put('\t'),
            'r' => return text.put('\r'),
            'b' => return text.put('\u{8}'),
            'f' => return text.put('\u{c}'),
            'v' => return text.put('\u{b}'),
            '0' => return text.put('\0'),
            // The line goes on.
            '\n' => return Some(()),
            'x' => self.digits(2)?,
            'u' if self.eat("{") => {
                let digits = self.take(|c| c.is_ascii_hexdigit());
                self.eat("}").then_some(digits)?
            }
            'u' => self.digits(4)?,
            other => return text.put(other),
        };
        let code = u32::from_str_radix(digits, 16).ok()?;
        match u16::try_from(code) {
            // Half of a pair, maybe.
            Ok(unit) => text.unit(unit),
            Err(_) => text.push(char::from_u32(code)?),
        }
        Some(())
    }

    fn digits(&mut self, count: usize) -> Option<&'a str> {
        let digits = self.rest().get(..count)?;
        self.at += count;
        Some(digits)
    }

    /// `{…}`. A field may be a variable's name alone; what is spread into it or
    /// named by an expression is left out.
    fn object(&mut self) -> Option<Value> {
        self.at += 1;
        let mut fields = Map::new();
        loop {
            self.space();
            let name = match self.next()? {
                b'}' => break,
                b',' => {
                    self.at += 1;
                    continue;
                }
                b'"' | b'\'' => self.string()?,
                b'.' | b'[' => {
                    self.skip();
                    continue;
                }
                _ => {
                    let name = self.name();
                    if name.is_empty() {
                        return None;
                    }
                    name.to_owned()
                }
            };
            self.space();
            let value = if self.eat(":") {
                self.value()
            } else if matches!(self.next()?, b',' | b'}') {
                self.variable(&name)
            } else {
                return None;
            };
            fields.insert(name, value);
        }
        self.at += 1;
        Some(fields.into())
    }

    /// `[…]`.
    fn array(&mut self) -> Option<Value> {
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.space();
            match self.next()? {
                b']' => break,
                b',' => self.at += 1,
                b'.' => self.skip(),
                b'}' | b')' | b';' => return None,
                _ => items.push(self.value()),
            }
        }
        self.at += 1;
        Some(items.into())
    }

    /// Go to the end of the expression, past the brackets and strings in it.
    fn skip(&mut self) {
        let mut open = 0_usize;
        while let Some(c) = self.next() {
            let from = self.at;
            match c {
                b'"' | b'\'' if self.string().is_some() => continue,
                b'`' if self.depth < DEPTH => {
                    self.depth += 1;
                    let whole = self.template(false).is_some();
                    self.depth -= 1;
                    if whole {
                        continue;
                    }
                }
                b',' | b';' if open == 0 => return,
                b'(' | b'[' | b'{' => open += 1,
                b')' | b']' | b'}' => {
                    if open == 0 {
                        return;
                    }
                    open -= 1;
                }
                _ => {}
            }
            self.at = from;
            self.take_one();
        }
    }
}

/// Text that is written in halves of characters where it has to be.
#[derive(Default)]
struct Units {
    text: String,
    /// The first half of a character.
    half: Option<u16>,
}

impl Units {
    fn push(&mut self, letter: char) {
        self.close();
        self.text.push(letter);
    }

    fn put(&mut self, letter: char) -> Option<()> {
        self.push(letter);
        Some(())
    }

    fn add(&mut self, text: &str) {
        self.close();
        self.text.push_str(text);
    }

    fn unit(&mut self, unit: u16) {
        let units = self.half.take().into_iter().chain([unit]);
        for letter in char::decode_utf16(units.collect::<Vec<_>>()) {
            match letter {
                Ok(letter) => self.text.push(letter),
                Err(half) if (0xd800..0xdc00).contains(&half.unpaired_surrogate()) => {
                    self.half = Some(half.unpaired_surrogate());
                }
                Err(_) => self.text.push(char::REPLACEMENT_CHARACTER),
            }
        }
    }

    fn close(&mut self) {
        if self.half.take().is_some() {
            self.text.push(char::REPLACEMENT_CHARACTER);
        }
    }

    fn finish(mut self) -> String {
        self.close();
        self.text
    }
}

/// A value as part of a text.
fn written(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// What stands for an expression whose value the script doesn't have.
fn placeholder(expression: &str) -> Value {
    let end = expression
        .char_indices()
        .nth(EXPRESSION)
        .map_or(expression.len(), |(at, _)| at);
    format!("${{{}}}", &expression[..end]).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What the only call of `script` is given.
    fn given(script: &str) -> Value {
        let mut calls = calls(script);
        assert_eq!(calls.len(), 1, "{calls:?}");
        calls.remove(0).given
    }

    #[test]
    fn every_call_is_found_with_what_it_is_given() {
        let script = r#"
            // Two at once.
            const [a, b] = await Promise.all([
              tools.exec_command({cmd: "rg -n \"x\" src", workdir: '/a', yield_time_ms: 1000}),
              tools.mcp__docs__search({"query": "it's", exact: true, tags: ["a", 'b'],}),
            ]);
            text(a.output); mytools.no({}); other.tools.no({});
            await tools.wait; tools.list_agents ( );"#;
        let calls: Vec<_> = calls(script)
            .into_iter()
            .map(|call| (call.name, call.given))
            .collect();
        assert_eq!(
            calls,
            [
                (
                    "exec_command",
                    json!({"cmd": r#"rg -n "x" src"#, "workdir": "/a", "yield_time_ms": 1000})
                ),
                (
                    "mcp__docs__search",
                    json!({"query": "it's", "exact": true, "tags": ["a", "b"]})
                ),
                ("list_agents", Value::Null),
            ]
        );
    }

    #[test]
    fn what_looks_like_a_call_in_a_text_is_none() {
        let names = |script| -> Vec<&str> { calls(script).iter().map(|call| call.name).collect() };
        let script = r#"
            const patch = `*** Begin Patch
            +    for tool in tools.iter() { tools.push("`".into()) }
            *** End Patch`;
            // tools.a() and "
            /* tools.b(' */
            const s = "tools.c()" + 'tools.d("x")';
            const lines = r.split(/["'`]/).map(l => l.replace(/[/"]\//g, "")), half = x / 2 / y;
            text(`${(await tools.apply_patch(patch)).output} tools.e() ${`${await tools.f({})}`}`);
            await tools.g(await tools.h("i"));"#;
        // (The backtick in the patch has to be escaped.)
        let script = script.replace("`\".into", "\\`\".into");
        assert_eq!(names(&script), ["apply_patch", "f", "g", "h"]);
        // A text that has no end is none.
        assert_eq!(names("it's\ntools.a(); don't"), ["a"]);
        assert_eq!(names("x = ` ; tools.a()"), ["a"]);
        assert_eq!(names("} ) tools.a() ] tools.b()"), ["a", "b"]);
        assert_eq!(
            names("toolset.a(); my.tools.b(); $tools.c(); tools.d"),
            [""; 0]
        );
    }

    #[test]
    fn strings_are_read_as_javascript_reads_them() {
        for (script, text) in [
            (
                r#"tools.a("\ttab\n\x41\u00e9\u{1f600}\ud83d\ude00\q")"#,
                "\ttab\nA\u{e9}\u{1f600}\u{1f600}q",
            ),
            ("tools.a(`one\ntwo \\` \\${x}`)", "one\ntwo ` ${x}"),
            (r"tools.a(String.raw`a\nb\`c`)", r"a\nb\`c"),
            (r#"tools.a("a" + 'b' + 1)"#, "ab1"),
            (r#"tools.a(["a", "b"].join("\n"))"#, "a\nb"),
            ("tools.a(`a`.trim())", "a"),
            (r#"tools.a("lone \ud83d half")"#, "lone \u{fffd} half"),
        ] {
            assert_eq!(given(script), text, "{script}");
        }
    }

    #[test]
    fn variables_are_looked_up_where_they_are_written_out() {
        let script = r#"
            const dir = "/a"; const cmd = `cd ${dir} && ls`;
            await tools.exec_command({cmd, workdir: dir, note: `${dir}/${file}`})"#;
        assert_eq!(
            given(script),
            json!({"cmd": "cd /a && ls", "workdir": "/a", "note": "/a/${file}"})
        );
        // The last one before the call, and not one whose name begins the same.
        let script = r#"const a = "1"; const ab = "2"; let a = "3"; const abc = "4";
            tools.x(a); const a = "5";"#;
        assert_eq!(given(script), "3");
    }

    #[test]
    fn what_is_not_written_out_stays_as_the_script_has_it() {
        let script = r#"for (const f of files) {
            await tools.exec_command({cmd: "cat " + f, workdir: roots[f], timeout: 5 * 60,
                env: {...process.env, A: "1"}, pick: ok ? "a" : "b", then: (r) => { g(r, "}") }}) }"#;
        assert_eq!(
            given(script),
            json!({"cmd": "cat ${f}", "workdir": "${roots[f]}", "timeout": "${5 * 60}",
                   "env": {"A": "1"}, "pick": r#"${ok ? "a" : "b"}"#,
                   "then": r#"${(r) => { g(r, "}") }}"#})
        );
        assert_eq!(given("tools.a(x"), "${x}");
        assert_eq!(given(r#"tools.a({cmd: "no end"#), r#"${{cmd: "no end}"#);
    }

    #[test]
    fn a_script_that_refers_to_itself_comes_to_an_end() {
        assert_eq!(given("const a = a; tools.x(a)"), "${a}");
        let mut script = "const v0 = 'x';".to_owned();
        for i in 1..60 {
            script += &format!("const v{i} = v{} + v{};", i - 1, i - 1);
        }
        script += "tools.x(v59)";
        assert!(given(&script).is_string());
        let deep = format!("tools.x({}1{})", "[".repeat(50_000), "]".repeat(50_000));
        assert!(given(&deep).is_array());
    }
}
