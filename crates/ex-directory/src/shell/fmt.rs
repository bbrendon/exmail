//! Output of the cmdlets: objects with ordered properties, shown like PowerShell's Format-Table and Format-List.

use super::Error;
use std::io::Write;

/// A property value.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Empty,
    Text(String),
    Bool(bool),
    Int(i64),
    /// A multi-valued property: `{a, b}`.
    Multi(Vec<String>),
}

impl Cell {
    pub fn text(s: impl Into<String>) -> Cell {
        let s: String = s.into();
        if s.is_empty() {
            Cell::Empty
        } else {
            Cell::Text(s)
        }
    }
    pub fn opt(s: Option<&str>) -> Cell {
        s.map_or(Cell::Empty, Cell::text)
    }
    pub fn multi<S: Into<String>>(v: impl IntoIterator<Item = S>) -> Cell {
        Cell::Multi(v.into_iter().map(Into::into).collect())
    }

    pub fn render(&self) -> String {
        match self {
            Cell::Empty => String::new(),
            Cell::Text(s) => s.clone(),
            Cell::Bool(true) => "True".into(),
            Cell::Bool(false) => "False".into(),
            Cell::Int(n) => n.to_string(),
            Cell::Multi(v) => format!("{{{}}}", v.join(", ")),
        }
    }
}

/// One output object.
#[derive(Debug, Clone, Default)]
pub struct Obj {
    pub props: Vec<(&'static str, Cell)>,
}

impl Obj {
    pub fn new() -> Obj {
        Obj::default()
    }
    pub fn with(mut self, name: &'static str, v: Cell) -> Obj {
        self.props.push((name, v));
        self
    }
    /// The same object with another value of one of its properties.
    pub fn replace(mut self, name: &str, v: Cell) -> Obj {
        if let Some(p) = self.props.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            p.1 = v;
        }
        self
    }
    pub fn get(&self, name: &str) -> Option<&Cell> {
        self.props
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, c)| c)
    }
}

/// How to show a result: the default view of the cmdlet, or the user's choice.
#[derive(Debug, Clone, Default)]
pub struct View {
    /// Columns of the default table; empty: list when there are more than 4 properties, else a table of all.
    pub table: &'static [&'static str],
    /// Properties of the default list (a `ListControl`), in the order of the format file; empty: no such view.
    pub list: &'static [&'static str],
}

/// `--fl` / `--ft` of the command line (the pipe to Format-List / Format-Table).
#[derive(Debug, Clone, PartialEq)]
pub enum Format {
    Default,
    List(Vec<String>),
    Table(Vec<String>),
}

fn pick<'a>(o: &'a Obj, names: &[String]) -> Result<Vec<(&'static str, &'a Cell)>, Error> {
    if names.is_empty() || names.iter().any(|n| n == "*") {
        return Ok(o.props.iter().map(|(n, c)| (*n, c)).collect());
    }
    let mut out = Vec::new();
    for n in names {
        // Format-List ignores properties an object does not have.
        if let Some((p, c)) = o.props.iter().find(|(p, _)| p.eq_ignore_ascii_case(n)) {
            out.push((*p, c));
        }
    }
    Ok(out)
}

/// Writes the objects.
pub fn write(out: &mut dyn Write, objs: &[Obj], view: &View, format: &Format) -> Result<(), Error> {
    if objs.is_empty() {
        return Ok(());
    }
    let io = |e: std::io::Error| Error::new(e.to_string());
    match format {
        Format::List(names) => write_list(out, objs, names).map_err(io),
        Format::Table(names) => write_table(out, objs, names).map_err(io),
        Format::Default => {
            if !view.list.is_empty() {
                let names: Vec<String> = view.list.iter().map(|s| (*s).to_owned()).collect();
                write_list(out, objs, &names).map_err(io)
            } else if !view.table.is_empty() {
                let names: Vec<String> = view.table.iter().map(|s| (*s).to_owned()).collect();
                write_table(out, objs, &names).map_err(io)
            } else if objs[0].props.len() > 4 {
                write_list(out, objs, &[]).map_err(io)
            } else {
                write_table(out, objs, &[]).map_err(io)
            }
        }
    }
}

fn write_list(out: &mut dyn Write, objs: &[Obj], names: &[String]) -> std::io::Result<()> {
    writeln!(out)?;
    for o in objs {
        let cols = pick(o, names).map_err(|e| std::io::Error::other(e.0))?;
        let width = cols.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
        for (n, c) in cols {
            // A value of several lines continues under the first one.
            let text = c
                .render()
                .replace("\r\n", "\n")
                .replace('\n', &format!("\n{}", " ".repeat(width + 3)));
            writeln!(out, "{n:<width$} : {text}")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn write_table(out: &mut dyn Write, objs: &[Obj], names: &[String]) -> std::io::Result<()> {
    let first = pick(&objs[0], names).map_err(|e| std::io::Error::other(e.0))?;
    let headers: Vec<&str> = first.iter().map(|(n, _)| *n).collect();
    let rows: Vec<Vec<String>> = objs
        .iter()
        .map(|o| {
            headers
                .iter()
                .map(|h| o.get(h).map(Cell::render).unwrap_or_default())
                .collect()
        })
        .collect();
    let widths: Vec<usize> = (0..headers.len())
        .map(|i| {
            rows.iter()
                .map(|r| r[i].chars().count())
                .chain([headers[i].len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    writeln!(out)?;
    let line = |cells: Vec<String>| {
        cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}", w = *w))
            .collect::<Vec<_>>()
            .join(" ")
    };
    writeln!(
        out,
        "{}",
        line(headers.iter().map(|h| (*h).to_owned()).collect())
    )?;
    writeln!(
        out,
        "{}",
        line(headers.iter().map(|h| "-".repeat(h.len())).collect())
    )?;
    for r in rows {
        writeln!(out, "{}", line(r))?;
    }
    writeln!(out)?;
    Ok(())
}
