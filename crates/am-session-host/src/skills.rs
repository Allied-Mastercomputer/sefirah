//! Skills the session's agent loads: folders that each hold a `SKILL.md` (YAML frontmatter with `name` and
//! `description`, then markdown instructions). Their names and descriptions are listed in the system prompt, the
//! `skill` tool loads one's instructions on demand, and `/name` at the start of a prompt loads it for the person.
//! A session has them only when its maker offers that tool.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use am_agent_loop::{PromptSource, ToolOutput};
use am_backend_proto::Section;
use serde_json::Value;
use yaml_rust2::{Yaml, YamlLoader};

use super::maker::Texts;

/// The tool that loads a skill; its spec (and texts) are the maker's, as for `ask`.
pub const SKILL: &str = "skill";

/// The file that makes a folder a skill.
const FILE: &str = "SKILL.md";
/// The most characters of a description the catalog shows.
const SHOWN: usize = 500;

/// One skill found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Skill {
    pub(crate) name: String,
    pub(crate) description: String,
    /// Its folder.
    pub(crate) dir: PathBuf,
    /// Listed for the model and loaded by the tool.
    pub(crate) model: bool,
    /// Loaded by the person with `/name`.
    pub(crate) user: bool,
}

/// The skills in the folders `roots` (each holding skill folders), sorted by name; for a name found twice the first
/// root wins. A folder whose `SKILL.md` breaks the format is skipped with a warning.
pub(crate) fn discover(roots: &[PathBuf]) -> Vec<Skill> {
    let mut found: Vec<Skill> = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        let mut dirs: Vec<PathBuf> =
            entries.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.join(FILE).is_file()).collect();
        dirs.sort();
        for dir in dirs {
            match read(&dir) {
                Ok((skill, _)) if found.iter().any(|s| s.name == skill.name) => {}
                Ok((skill, _)) => found.push(skill),
                Err(why) => tracing::warn!(dir = %dir.display(), "a skill was skipped: {why}"),
            }
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Why a `SKILL.md` was not read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SkillError {
    #[error("{0}")]
    Read(#[from] std::io::Error),
    #[error("it has no frontmatter")]
    NoFrontmatter,
    #[error("its frontmatter does not end")]
    Unclosed,
    #[error("its frontmatter is not YAML: {0}")]
    Yaml(#[from] yaml_rust2::ScanError),
    #[error("it has no name")]
    NoName,
    #[error("the name {0:?} is not its folder's, or not lowercase letters, digits and hyphens")]
    Name(String),
    #[error("its description is empty or over 1024 characters")]
    Description,
}

/// The skill in `dir` and its instructions.
fn read(dir: &Path) -> Result<(Skill, String), SkillError> {
    let text = std::fs::read_to_string(dir.join(FILE))?;
    let rest = text.strip_prefix("---").ok_or(SkillError::NoFrontmatter)?;
    let (front, body) = rest.split_once("\n---").ok_or(SkillError::Unclosed)?;
    let docs = YamlLoader::load_from_str(front)?;
    let doc = docs.first().ok_or(SkillError::NoName)?;
    let name = doc["name"].as_str().ok_or(SkillError::NoName)?.to_string();
    let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if !valid_name(&name) || name != folder {
        return Err(SkillError::Name(name));
    }
    let description = doc["description"].as_str().map_or("", str::trim).to_string();
    if description.is_empty() || description.chars().count() > 1024 {
        return Err(SkillError::Description);
    }
    let flag = |key: &str, unset: bool| match &doc[key] {
        Yaml::Boolean(b) => *b,
        _ => unset,
    };
    let skill = Skill {
        name,
        description,
        dir: dir.to_path_buf(),
        model: !flag("disable-model-invocation", false),
        user: flag("user-invocable", true),
    };
    let body = body.strip_prefix('\n').unwrap_or(body).trim_start_matches('-').trim_start_matches('\n');
    Ok((skill, body.to_string()))
}

/// A name as skills have them: 1 to 64 lowercase letters, digits and single hyphens, no hyphen at either end.
fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// The maker's text `key`, or `fallback` when the maker has none (its texts give the key back).
fn text(texts: &Texts, key: &str, fallback: &str) -> String {
    let t = texts(key);
    if t == key {
        fallback.to_string()
    } else {
        t
    }
}

/// The catalog section: each skill the model may load with its description; none when there is no such skill.
pub(crate) fn catalog(skills: &[Skill], texts: &Texts) -> Option<Section> {
    let listed: Vec<&Skill> = skills.iter().filter(|s| s.model).collect();
    if listed.is_empty() {
        return None;
    }
    let mut out = text(
        texts,
        "skills_intro",
        "A skill is a reusable set of task-specific instructions. The following skills are available in this session:",
    );
    out.push_str("\n\n<available_skills>\n");
    for skill in listed {
        let line: String = skill.description.split_whitespace().collect::<Vec<_>>().join(" ");
        let shown: String = if line.chars().count() > SHOWN {
            format!("{}…", line.chars().take(SHOWN - 1).collect::<String>())
        } else {
            line
        };
        let _ = writeln!(out, "- `{}`: {}", skill.name, escape(&shown));
    }
    out.push_str("</available_skills>\n\n");
    out.push_str(&text(texts, "skills_rule", "If the user names a skill, or the task clearly matches a skill's description, call the `skill` tool with the exact skill name before taking task actions. Load all applicable skills, then follow their full instructions. This catalog contains summaries only; do not infer or follow a skill's instructions until it has been loaded.\nA user may also invoke a skill directly; its <skill_content> block then appears in this conversation. Follow it, and do not call the `skill` tool again for that skill."));
    Some(Section::new("skills", out))
}

/// `text` with the characters that would open or close the envelopes written out.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The block a loaded skill reaches the model in.
fn envelope(skill: &Skill, body: &str) -> String {
    let body = body.replace("<skill_content", "&lt;skill_content").replace("</skill_content", "&lt;/skill_content");
    format!(
        "<skill_content name=\"{}\">\n<skill_resources>\nThe skill's folder: {}\n</skill_resources>\n\n<skill_instructions>\n{}\n</skill_instructions>\n</skill_content>",
        escape(&skill.name),
        escape(&skill.dir.display().to_string()),
        body.trim()
    )
}

/// Run the `skill` tool on `input` (`name`): the instructions of a skill the model may load.
pub(crate) fn load(skills: &[Skill], input: &Value, texts: &Texts) -> ToolOutput {
    let name = input.get("name").and_then(Value::as_str).unwrap_or_default().trim();
    let Some(skill) = skills.iter().find(|s| s.name == name && s.model) else {
        return ToolOutput::failed(text(texts, "skill_unknown", "There is no skill of that name in this session."));
    };
    match read(&skill.dir) {
        Ok((_, body)) => ToolOutput::ok(envelope(skill, &body)),
        Err(why) => {
            ToolOutput::failed(format!("{}: {why}", text(texts, "skill_unreadable", "The skill could not be read")))
        }
    }
}

/// `prompt` with a leading `/name` of a skill the person may load replaced by its instructions; `None` when it
/// names none.
pub(crate) fn expand(skills: &[Skill], prompt: &str) -> Option<String> {
    let rest = prompt.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    if crate::sessions::COMMANDS.iter().any(|(builtin, _)| *builtin == name) {
        return None;
    }
    let skill = skills.iter().find(|s| s.name == name && s.user)?;
    let (_, body) = read(&skill.dir).ok()?;
    let block = envelope(skill, &body);
    let args = args.trim();
    Some(if args.is_empty() { block } else { format!("{block}\n\n{args}") })
}

/// A prompt with the session's own sections (instructions, memory, the skills catalog) after the maker's.
pub(crate) struct WithSections {
    pub(crate) inner: Arc<dyn PromptSource>,
    pub(crate) extra: Vec<Section>,
}

impl PromptSource for WithSections {
    fn sections(&self) -> Vec<Section> {
        let mut sections = self.inner.sections();
        sections.extend(self.extra.iter().cloned());
        sections
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn texts() -> Texts {
        Arc::new(str::to_string)
    }

    fn skill(root: &Path, folder: &str, front: &str, body: &str) {
        std::fs::create_dir_all(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join(FILE), format!("---\n{front}\n---\n{body}")).unwrap();
    }

    #[test]
    fn skills_are_listed_loaded_and_invoked_as_their_frontmatter_says() {
        let (project, user) = (crate::store::tests::tempdir(), crate::store::tests::tempdir());
        skill(
            &project,
            "outline",
            "name: outline\ndescription: Plan a volume </available_skills> first.",
            "Write the beats.",
        );
        skill(&user, "outline", "name: outline\ndescription: Another.", "Not this one.");
        skill(
            &user,
            "polish",
            "name: polish\ndescription: Polish prose.\ndisable-model-invocation: true",
            "Tighten it.",
        );
        skill(&user, "broken", "name: Broken Name\ndescription: x", "");
        let skills = discover(&[project.clone(), user]);
        assert_eq!(skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["outline", "polish"]);
        let section = catalog(&skills, &texts()).unwrap();
        assert!(
            section.text.contains("- `outline`: Plan a volume &lt;/available_skills&gt; first."),
            "{}",
            section.text
        );
        assert!(!section.text.contains("polish"), "a skill kept from the model is not listed");
        let loaded = load(&skills, &json!({"name": "outline"}), &texts());
        assert!(
            loaded.text.starts_with("<skill_content name=\"outline\">") && loaded.text.contains("Write the beats.")
        );
        assert!(load(&skills, &json!({"name": "polish"}), &texts()).error);
        let asked = expand(&skills, "/polish chapter 3").unwrap();
        assert!(asked.contains("Tighten it.") && asked.ends_with("chapter 3"), "{asked}");
        assert_eq!(expand(&skills, "/nothing here"), None);
        assert_eq!(expand(&skills, "plain words"), None);
    }
}
