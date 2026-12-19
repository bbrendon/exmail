//! The slab manifest of the OWA client: which script, style and string files make up each client module ("slab")
//! for the enabled features and the layout.
//!
//! Exchange reads `prem/<version>/manifests/slabmanifest.standard.<layout>.xml` (`SlabManifestLoader`), picks one
//! binding per slab for the enabled features (`SlabManifest.GetSlabs`, `SlabDefinition.GetSlab`,
//! `BootSlabDefinition.FindClosestBinding`), pulls in the slabs the picked ones depend on, and writes the result as
//! JSON (`DataContractJsonSerializer` of `Dictionary<string, Slab>`) into the page. The boot slab also tells the page
//! which scripts and strings to load. This module does the same from the client files in `client_dir`.

use crate::ewsjson::{Dom, parse_xml};
use std::collections::HashSet;
use std::path::Path;

/// The resource layout of the client; exmail serves the desktop one (`Mouse`).
pub const LAYOUT_FILE: &str = "mouse";
const LAYOUT_TAG: &str = "Mouse";

#[derive(Clone, Debug, Default)]
pub struct Res {
    pub layout: Option<String>,
    pub name: String,
    pub kind: Option<String>,
    pub deferrable: bool,
}

impl Res {
    fn for_layout(&self) -> bool {
        self.layout.as_deref().is_none_or(|l| l.eq_ignore_ascii_case(LAYOUT_TAG))
    }
}

#[derive(Clone, Debug, Default)]
struct Binding {
    scope: Option<String>,
    features: Vec<String>,
    dependencies: Vec<String>,
    configurations: Vec<Res>,
    sources: Vec<Res>,
    packaged_sources: Vec<Res>,
    styles: Vec<Res>,
    strings: Vec<Res>,
    packaged_strings: Vec<Res>,
}

impl Binding {
    fn is_default(&self) -> bool {
        self.scope.as_deref().is_none_or(|s| s.trim().is_empty()) && self.features.is_empty()
    }
    fn implements(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f.eq_ignore_ascii_case(feature))
    }
}

#[derive(Clone, Debug, Default)]
struct Definition {
    name: String,
    types: Vec<String>,
    templates: Vec<String>,
    included: Vec<String>,
    bindings: Vec<Binding>,
}

/// One slab for the layout and features, as it goes into the page.
#[derive(Clone, Debug, Default)]
pub struct Slab {
    dependencies: Vec<String>,
    types: Vec<String>,
    templates: Vec<String>,
    styles: Vec<Res>,
    configurations: Vec<Res>,
    pub sources: Vec<Res>,
    pub packaged_sources: Vec<Res>,
    pub strings: Vec<Res>,
    pub packaged_strings: Vec<Res>,
    included: Vec<String>,
    /// Features of the boot slab's bindings that the page must not offer as client features.
    pub not_supported: HashSet<String>,
}

impl Slab {
    pub fn styles(&self) -> &[Res] {
        &self.styles
    }
}

pub struct Manifest {
    defs: Vec<Definition>,
}

fn texts(d: &Dom, tag: &str, child: &str, attr: &str) -> Vec<String> {
    d.children
        .iter()
        .find(|c| c.name == tag)
        .map(|n| n.children.iter().filter(|c| c.name == child).filter_map(|c| c.attr(attr).map(str::to_owned)).collect())
        .unwrap_or_default()
}

fn resources(d: &Dom, tag: &str, name_attr: &str, deferrable: &dyn Fn(&str) -> bool) -> Vec<Res> {
    d.children
        .iter()
        .find(|c| c.name == tag)
        .map(|n| {
            n.children
                .iter()
                .map(|c| {
                    let name = c.attr(name_attr).unwrap_or("").to_owned();
                    Res {
                        layout: c.attr("layout").map(str::to_owned),
                        deferrable: deferrable(&name),
                        kind: c.attr("type").map(str::to_owned),
                        name,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `SlabSourceFile.GetInitSliceName` / `GetDeferSliceName`.
fn slice_names(file: &str) -> (String, String) {
    let stem = file.strip_suffix(".js").unwrap_or(file);
    let init = format!("{stem}.init.js");
    // Regex.Replace(fileName, "\.\d\.", ".")
    let mut out = String::new();
    let b: Vec<char> = file.chars().collect();
    let mut i = 0;
    while i < b.len() {
        if b[i] == '.' && i + 2 < b.len() && b[i + 1].is_ascii_digit() && b[i + 2] == '.' {
            out.push('.');
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    let defer = format!("{}.defer.js", out.strip_suffix(".js").unwrap_or(&out));
    (init, defer)
}

impl Manifest {
    /// Loads `manifests/slabmanifest.standard.<layout>.xml` of `prem/<version>` under the client directory.
    pub fn load(client_dir: &Path, version: &str) -> Result<Manifest, String> {
        let base = client_dir.join("prem").join(version);
        let xml = std::fs::read_to_string(base.join("manifests").join(format!("slabmanifest.standard.{LAYOUT_FILE}.xml")))
            .map_err(|e| format!("slab manifest: {e}"))?;
        // Scripts that exist as init and defer slices are deferrable (SlabManifestLoader.DiscoverDeferrableSources).
        let files: HashSet<String> = std::fs::read_dir(base.join("scripts"))
            .map(|d| d.flatten().filter_map(|e| e.file_name().to_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let deferrable_file = |n: &str| {
            let (i, d) = slice_names(n);
            files.contains(&i) && files.contains(&d)
        };
        let root = parse_xml(xml.trim_start_matches('\u{feff}'))?;
        let mut defs = Vec::new();
        for s in root.children.iter().filter(|c| c.name == "slab") {
            let name = s.attr("name").unwrap_or("").to_owned();
            let boot = name == "boot";
            let nodefer = |_: &str| false;
            let defer: &dyn Fn(&str) -> bool = if boot { &deferrable_file } else { &nodefer };
            let mut def = Definition {
                types: texts(s, "types", "type", "name"),
                templates: texts(s, "templates", "template", "name"),
                included: texts(s, "includedSlabs", "includedSlab", "name"),
                name,
                bindings: Vec::new(),
            };
            if let Some(bs) = s.children.iter().find(|c| c.name == "bindings") {
                for b in bs.children.iter().filter(|c| c.name == "binding") {
                    let packaged_styles = resources(b, "packagedStyles", "name", &|_| false);
                    let styles = if packaged_styles.is_empty() { resources(b, "styles", "name", &|_| false) } else { packaged_styles };
                    def.bindings.push(Binding {
                        scope: b.children.iter().find(|c| c.name == "scope").map(|c| c.text.trim().to_owned()),
                        features: texts(b, "features", "feature", "name"),
                        dependencies: texts(b, "dependencies", "dependency", "slab"),
                        configurations: resources(b, "configurations", "type", &|_| false),
                        sources: resources(b, "sources", "name", defer),
                        packaged_sources: resources(b, "packagedSources", "name", defer),
                        styles,
                        strings: resources(b, "strings", "name", &|_| false),
                        packaged_strings: resources(b, "packagedStrings", "name", &|_| false),
                    });
                }
            }
            defs.push(def);
        }
        // The boot slab is added last to the dictionary (SlabManifest constructor).
        if let Some(i) = defs.iter().position(|d| d.name == "boot") {
            let boot = defs.remove(i);
            defs.push(boot);
        }
        Ok(Manifest { defs })
    }

    fn slab_for(def: &Definition, b: &Binding) -> Slab {
        let keep = |v: &[Res]| v.iter().filter(|r| r.for_layout()).cloned().collect::<Vec<_>>();
        let mut deps: Vec<String> = Vec::new();
        for d in &b.dependencies {
            if !deps.contains(d) {
                deps.push(d.clone());
            }
        }
        let mut cfg: Vec<Res> = Vec::new();
        for c in &b.configurations {
            if c.for_layout() && !cfg.iter().any(|x| x.name == c.name && x.layout == c.layout) {
                cfg.push(c.clone());
            }
        }
        Slab {
            dependencies: deps,
            types: def.types.clone(),
            templates: def.templates.clone(),
            styles: keep(&b.styles),
            configurations: cfg,
            sources: keep(&b.sources),
            packaged_sources: keep(&b.packaged_sources),
            strings: keep(&b.strings),
            packaged_strings: keep(&b.packaged_strings),
            included: def.included.clone(),
            not_supported: HashSet::new(),
        }
    }

    fn definition(&self, name: &str) -> Option<&Definition> {
        self.defs.iter().find(|d| d.name == name)
    }

    /// `BootSlabDefinition.GetSlab(features, layout)`: the binding with the most of the enabled features, all of
    /// whose features are enabled.
    pub fn boot_slab(&self, features: &[String]) -> Result<Slab, String> {
        let def = self.definition("boot").ok_or("manifest has no boot slab")?;
        let enabled: HashSet<&str> = features.iter().map(String::as_str).collect();
        let mut best: Option<&Binding> = None;
        let mut best_n: i32 = -1;
        let mut exact: Option<&Binding> = None;
        for b in &def.bindings {
            if b.features.iter().any(|f| !enabled.contains(f.as_str())) {
                continue;
            }
            let n = b.features.iter().filter(|f| enabled.contains(f.as_str())).count() as i32;
            if n as usize == enabled.len() && b.features.len() == n as usize {
                exact = Some(b);
                break;
            }
            if best_n < n {
                best = Some(b);
                best_n = n;
            }
        }
        let b = exact.or(best).or_else(|| def.bindings.iter().find(|b| b.is_default())).ok_or("no boot binding")?;
        let mut slab = Self::slab_for(def, b);
        let all: HashSet<String> = def.bindings.iter().flat_map(|b| b.features.iter().cloned()).collect();
        let chosen: HashSet<&String> = b.features.iter().collect();
        slab.not_supported = all.into_iter().filter(|f| enabled.contains(f.as_str()) && !chosen.contains(f)).collect();
        Ok(slab)
    }

    /// `SlabManifest.GetSlabs`: every slab for the enabled features plus the slabs they depend on.
    pub fn slabs(&self, features: &[String]) -> Result<Vec<(String, Slab)>, String> {
        let mut out: Vec<(String, Slab)> = Vec::new();
        let mut deps: Vec<(String, Vec<String>)> = Vec::new();
        let set = |out: &mut Vec<(String, Slab)>, k: &str, s: Slab| match out.iter_mut().find(|(n, _)| n == k) {
            Some(e) => e.1 = s,
            None => out.push((k.to_owned(), s)),
        };
        for def in &self.defs {
            let matching: Vec<String> = features.iter().filter(|f| def.bindings.iter().any(|b| b.implements(f))).cloned().collect();
            if def.name == "boot" {
                let s = self.boot_slab(features)?;
                set(&mut out, &def.name, s);
            } else if !matching.is_empty() {
                let b = def
                    .bindings
                    .iter()
                    .find(|b| matching.iter().any(|f| b.implements(f)))
                    .ok_or_else(|| format!("no binding for {}", def.name))?;
                set(&mut out, &def.name, Self::slab_for(def, b));
                deps.push((def.name.clone(), b.dependencies.clone()));
            } else if let Some(b) = def.bindings.iter().find(|b| b.is_default()) {
                set(&mut out, &def.name, Self::slab_for(def, b));
                deps.push((def.name.clone(), b.dependencies.clone()));
            }
        }
        // IncludeSlabsDependencies
        loop {
            let missing: HashSet<String> = deps.iter().flat_map(|(_, d)| d.iter()).filter(|d| !out.iter().any(|(n, _)| n == *d)).cloned().collect();
            if missing.is_empty() {
                break;
            }
            deps.clear();
            for def in self.defs.iter().filter(|d| missing.contains(&d.name)) {
                let matching: Vec<&String> = features.iter().filter(|f| def.bindings.iter().any(|b| b.implements(f))).collect();
                let b = if let Some(f) = matching.first() {
                    def.bindings.iter().find(|b| b.implements(f))
                } else if let Some(b) = def.bindings.iter().find(|b| b.is_default()) {
                    Some(b)
                } else {
                    def.bindings.iter().find(|b| !b.features.is_empty())
                };
                let b = b.ok_or_else(|| format!("no binding for {}", def.name))?;
                set(&mut out, &def.name, Self::slab_for(def, b));
                deps.push((def.name.clone(), b.dependencies.clone()));
            }
            if deps.is_empty() {
                break;
            }
        }
        Ok(out)
    }

    /// The manifest as the page embeds it (`DataContractJsonSerializer`, simple dictionary format).
    pub fn slabs_json(&self, features: &[String]) -> Result<String, String> {
        let slabs = self.slabs(features)?;
        let mut o = String::from("{");
        for (i, (name, s)) in slabs.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str(&format!("{}:", js(name)));
            slab_json(&mut o, s);
        }
        o.push('}');
        Ok(o)
    }
}

fn js(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '/' => o.push_str("\\/"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn strs(v: &[String]) -> String {
    format!("[{}]", v.iter().map(|s| js(s)).collect::<Vec<_>>().join(","))
}

fn res_array(v: &[Res], deferrable: bool, kind: bool, config: bool) -> String {
    let items: Vec<String> = v
        .iter()
        .map(|r| {
            let mut m: Vec<String> = Vec::new();
            if let Some(l) = &r.layout {
                m.push(format!("\"layout\":{}", js(l)));
            }
            if deferrable && r.deferrable {
                m.push("\"isDeferrable\":true".to_owned());
            }
            if !config {
                m.push(format!("\"name\":{}", js(&r.name)));
            }
            if kind || config {
                if config {
                    m.push(format!("\"type\":{}", js(&r.name)));
                } else if let Some(k) = &r.kind {
                    m.push(format!("\"type\":{}", js(k)));
                }
            }
            format!("{{{}}}", m.join(","))
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn slab_json(o: &mut String, s: &Slab) {
    o.push('{');
    o.push_str(&format!("\"Dependencies\":{},", strs(&s.dependencies)));
    o.push_str(&format!("\"Types\":{},", strs(&s.types)));
    o.push_str(&format!("\"Templates\":{},", strs(&s.templates)));
    o.push_str(&format!("\"Styles\":{},", res_array(&s.styles, false, true, false)));
    o.push_str(&format!("\"Configurations\":{},", res_array(&s.configurations, false, false, true)));
    o.push_str(&format!("\"Sources\":{},", res_array(&s.sources, true, false, false)));
    o.push_str(&format!("\"PackagedSources\":{},", res_array(&s.packaged_sources, true, false, false)));
    o.push_str(&format!("\"Strings\":{},", res_array(&s.strings, false, true, false)));
    o.push_str(&format!("\"PackagedStrings\":{},", res_array(&s.packaged_strings, false, true, false)));
    o.push_str(&format!("\"IncludedSlabs\":{}", strs(&s.included)));
    o.push('}');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_names_follow_the_slab_source_file_rules() {
        assert_eq!(slice_names("boot.owaframe.0.mouse.js"), ("boot.owaframe.0.mouse.init.js".to_owned(), "boot.owaframe.mouse.defer.js".to_owned()));
        assert_eq!(slice_names("a.js"), ("a.init.js".to_owned(), "a.defer.js".to_owned()));
    }

    fn manifest() -> Manifest {
        let dir = tempfile::tempdir().unwrap();
        let m = dir.path().join("prem/1/manifests");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::create_dir_all(dir.path().join("prem/1/scripts")).unwrap();
        std::fs::write(
            m.join("slabmanifest.standard.mouse.xml"),
            r#"<?xml version="1.0"?><slabManifest>
<slab name="boot"><types><type name="t1"/></types><bindings>
 <binding><scope>WorldWide</scope><features><feature name="F1"/></features><sources><source name="a.js"/><source name="m.js" layout="Mouse"/><source name="n.js" layout="TWide"/></sources></binding>
 <binding><dependencies/><features/><sources><source name="d.js"/></sources></binding>
</bindings><includedSlabs><includedSlab name="boot"/></includedSlabs></slab>
<slab name="x"><bindings><binding><dependencies><dependency slab="y"/></dependencies><features/><sources><source name="x.js"/></sources></binding></bindings></slab>
<slab name="y"><bindings><binding><features><feature name="G"/></features><sources><source name="y.js"/></sources></binding></bindings></slab>
<slab name="z"><bindings><binding><features><feature name="H"/></features></binding></bindings></slab>
</slabManifest>"#,
        )
        .unwrap();
        Manifest::load(dir.path(), "1").unwrap()
    }

    #[test]
    fn picks_bindings_by_feature_and_pulls_in_dependencies() {
        let m = manifest();
        let f1 = vec!["F1".to_owned()];
        let boot = m.boot_slab(&f1).unwrap();
        assert_eq!(boot.sources.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["a.js", "m.js"]);
        assert_eq!(m.boot_slab(&[]).unwrap().sources[0].name, "d.js");
        let slabs = m.slabs(&f1).unwrap();
        let names: Vec<&str> = slabs.iter().map(|(n, _)| n.as_str()).collect();
        // x by default, y because x depends on it, z not (its feature is off), boot last
        assert_eq!(names, ["x", "boot", "y"]);
        let json = m.slabs_json(&f1).unwrap();
        assert!(json.starts_with("{\"x\":{\"Dependencies\":[\"y\"],\"Types\":[],\"Templates\":[],\"Styles\":[],\"Configurations\":[],\"Sources\":[{\"name\":\"x.js\"}]"), "{json}");
        assert!(json.contains("\"boot\":{\"Dependencies\":[],\"Types\":[\"t1\"]"), "{json}");
    }
}
