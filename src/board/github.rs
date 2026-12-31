//! The pull requests of a project's agent sessions on GitHub, through the gh CLI.
//! One question to GitHub answers for all sessions at once.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fmt::Write;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use super::{PrLink, PrStage};
use crate::AppResult;
use crate::command_runner::run_bounded;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const PR_FIELDS: &str =
    "{number title url state isDraft viewerDidAuthor headRepository{nameWithOwner}}";

/// What the log of a conversation says about its pull request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrClue {
    /// The page of the last one its agent worked on.
    pub url: Option<String>,
    /// The branch it was on last.
    pub branch: Option<String>,
}

/// The pull request of each conversation that has one, open or merged. This can
/// take seconds, and asks GitHub nothing when no clue leads there.
pub fn pull_requests(
    root: &Path,
    clues: &HashMap<String, PrClue>,
) -> AppResult<HashMap<String, PrLink>> {
    let question = Question::new(remotes(root), clues);
    let Some(query) = question.query() else {
        return Ok(HashMap::new());
    };
    let answer = question.read(&ask(&query)?);
    Ok(clues
        .iter()
        .filter_map(|(id, clue)| Some((id.clone(), answer.find(clue)?.clone())))
        .collect())
}

fn ask(query: &str) -> AppResult<Value> {
    let program = std::env::var_os("AGTK_GITHUB_BIN")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("gh"));
    let mut command = Command::new(program);
    command.args(["api", "graphql", "-f", &format!("query={query}")]);
    let output = run_bounded(command, COMMAND_TIMEOUT, OUTPUT_LIMIT)?;
    // gh fails when one repository is gone, and still prints what it found.
    serde_json::from_str::<Value>(&output.stdout)
        .ok()
        .filter(|answer| answer["data"].is_object())
        .ok_or_else(|| format!("gh could not read pull requests: {}", output.stderr.trim()).into())
}

/// The project's repositories on GitHub, as `owner/name`. A fork has more than one.
fn remotes(root: &Path) -> BTreeSet<String> {
    crate::git::optional(root, ["config", "--get-regexp", r"^remote\..*\.url$"])
        .iter()
        .flat_map(|remotes| remotes.lines())
        .filter_map(|line| crate::projects::remote_web_url(line.split_once(' ')?.1))
        .filter_map(|url| Some(url.strip_prefix("https://github.com/")?.to_lowercase()))
        .filter(|repository| repository.split('/').count() == 2)
        .collect()
}

/// The repository and the number in the address of a pull request.
fn parse_url(url: &str) -> Option<(String, u64)> {
    let mut parts = url.strip_prefix("https://github.com/")?.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if owner.is_empty() || name.is_empty() || parts.next()? != "pull" {
        return None;
    }
    let number = parts.next()?.parse().ok()?;
    Some((format!("{owner}/{name}").to_lowercase(), number))
}

struct Question {
    remotes: BTreeSet<String>,
    /// The pull requests to look up, by repository. A remote can have none.
    numbers: BTreeMap<String, BTreeSet<u64>>,
    branches: Vec<String>,
}

impl Question {
    fn new(remotes: BTreeSet<String>, clues: &HashMap<String, PrClue>) -> Self {
        let mut numbers = BTreeMap::<String, BTreeSet<u64>>::new();
        for (repository, number) in clues
            .values()
            .filter_map(|clue| parse_url(clue.url.as_deref()?))
        {
            numbers.entry(repository).or_default().insert(number);
        }
        let branches = clues
            .values()
            .filter_map(|clue| clue.branch.clone())
            .collect::<BTreeSet<_>>();
        if !branches.is_empty() {
            for remote in &remotes {
                numbers.entry(remote.clone()).or_default();
            }
        }
        Self {
            remotes,
            numbers,
            branches: branches.into_iter().collect(),
        }
    }

    fn query(&self) -> Option<String> {
        if self.numbers.is_empty() {
            return None;
        }
        let mut query = String::from("{");
        for (index, (repository, numbers)) in self.numbers.iter().enumerate() {
            let (owner, name) = repository.split_once('/')?;
            // A GraphQL string has the escapes of a JSON one.
            let (owner, name) = (Value::from(owner), Value::from(name));
            let _ = write!(
                query,
                "r{index}:repository(owner:{owner},name:{name}){{defaultBranchRef{{name}}"
            );
            for number in numbers {
                let _ = write!(query, " p{number}:pullRequest(number:{number}){PR_FIELDS}");
            }
            if self.remotes.contains(repository) {
                for (index, branch) in self.branches.iter().enumerate() {
                    let branch = Value::from(branch.as_str());
                    let _ = write!(
                        query,
                        " b{index}:pullRequests(headRefName:{branch},first:5,states:[OPEN,MERGED],\
                         orderBy:{{field:CREATED_AT,direction:DESC}}){{nodes{PR_FIELDS}}}"
                    );
                }
            }
            query.push('}');
        }
        query.push('}');
        Some(query)
    }

    fn read(&self, answer: &Value) -> Answer {
        let mut found = Answer::default();
        for (index, (repository, numbers)) in self.numbers.iter().enumerate() {
            let read = &answer["data"][format!("r{index}")];
            for number in numbers {
                if let Some(link) = pr_link(&read[format!("p{number}")]) {
                    found.linked.insert((repository.clone(), *number), link);
                }
            }
            for (index, branch) in self.branches.iter().enumerate() {
                // Pull requests come out of a branch such as main only by accident.
                if read["defaultBranchRef"]["name"] == branch.as_str() {
                    continue;
                }
                let links = read[format!("b{index}")]["nodes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    // Someone else's fork can have a branch of the same name.
                    .filter(|node| {
                        let head = node["headRepository"]["nameWithOwner"].as_str();
                        head.is_some_and(|head| self.remotes.contains(&head.to_lowercase()))
                    })
                    .filter_map(pr_link);
                found
                    .on_branch
                    .entry(branch.clone())
                    .or_default()
                    .extend(links);
            }
        }
        found
    }
}

#[derive(Default)]
struct Answer {
    linked: HashMap<(String, u64), PrLink>,
    /// The newest first in each repository.
    on_branch: HashMap<String, Vec<PrLink>>,
}

impl Answer {
    /// An open one comes before a merged one, and the one the agent worked on
    /// before the one of its branch.
    fn find(&self, clue: &PrClue) -> Option<&PrLink> {
        let linked = clue
            .url
            .as_deref()
            .and_then(parse_url)
            .and_then(|key| self.linked.get(&key));
        let on_branch = clue
            .branch
            .as_ref()
            .and_then(|branch| self.on_branch.get(branch));
        linked
            .into_iter()
            .chain(on_branch.into_iter().flatten())
            .min_by_key(|link| link.stage == PrStage::Merged)
    }
}

/// None for one that was closed without a merge: nothing came of it.
fn pr_link(node: &Value) -> Option<PrLink> {
    Some(PrLink {
        id: node["number"].as_u64()?,
        title: node["title"].as_str()?.to_owned(),
        url: node["url"]
            .as_str()
            .filter(|url| url.starts_with("https://github.com/"))?
            .to_owned(),
        is_own: node["viewerDidAuthor"] == true,
        stage: match node["state"].as_str()? {
            "MERGED" => PrStage::Merged,
            "OPEN" if node["isDraft"] == true => PrStage::Draft,
            "OPEN" => PrStage::InReview,
            _ => return None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn clue(url: Option<&str>, branch: Option<&str>) -> PrClue {
        PrClue {
            url: url.map(str::to_owned),
            branch: branch.map(str::to_owned),
        }
    }

    fn node(number: u64, state: &str, head: &str) -> Value {
        json!({"number":number,"title":format!("PR {number}"),"state":state,"isDraft":false,
            "url":format!("https://github.com/me/shop/pull/{number}"),"viewerDidAuthor":true,
            "headRepository":{"nameWithOwner":head}})
    }

    #[test]
    fn only_the_page_of_a_github_pull_request_is_one() {
        let shop = Some(("me/shop".to_owned(), 20));
        assert_eq!(parse_url("https://github.com/Me/shop/pull/20"), shop);
        assert_eq!(parse_url("https://github.com/me/shop/pull/20/files"), shop);
        for other in [
            "https://github.com/me/shop/issues/20",
            "https://github.com/me/shop/pull/new",
            "https://github.com//shop/pull/20",
            "https://example.com/me/shop/pull/20",
        ] {
            assert_eq!(parse_url(other), None, "{other}");
        }
    }

    #[test]
    fn github_is_only_asked_when_a_clue_leads_there() {
        let clues = |clue| HashMap::from([("a".to_owned(), clue)]);
        let ask = |remotes: &[&str], clue| {
            let remotes = remotes.iter().map(|&remote| remote.to_owned()).collect();
            Question::new(remotes, &clues(clue)).query()
        };
        assert_eq!(ask(&[], clue(None, Some("pay"))), None);
        assert_eq!(ask(&["me/shop"], clue(None, None)), None);
        let query = ask(&["me/shop"], clue(None, Some("a\"b"))).unwrap();
        assert!(
            query.contains(r#"r0:repository(owner:"me",name:"shop")"#),
            "{query}"
        );
        assert!(
            query.contains(r#"b0:pullRequests(headRefName:"a\"b","#),
            "{query}"
        );
        // Another repository than the project's own has only the linked one.
        let other = clue(Some("https://github.com/you/tool/pull/2"), Some("pay"));
        let query = ask(&[], other).unwrap();
        assert!(query.contains("p2:pullRequest(number:2)"), "{query}");
        assert!(!query.contains("headRefName"), "{query}");
    }

    #[test]
    fn a_conversation_gets_its_open_pull_request_or_else_the_merged_one() {
        let linked = |number: u64| format!("https://github.com/me/shop/pull/{number}");
        let clues = HashMap::from([
            ("merged".to_owned(), clue(Some(&linked(1)), Some("main"))),
            ("closed".to_owned(), clue(Some(&linked(2)), None)),
            ("next".to_owned(), clue(Some(&linked(1)), Some("pay"))),
            ("fork".to_owned(), clue(None, Some("patch-1"))),
        ]);
        let question = Question::new(BTreeSet::from(["me/shop".to_owned()]), &clues);
        assert_eq!(question.branches, ["main", "patch-1", "pay"]);
        let answer = question.read(&json!({"data":{"r0":{
            "defaultBranchRef":{"name":"main"},
            "p1":node(1, "MERGED", "you/shop"),
            "p2":node(2, "CLOSED", "me/shop"),
            "b0":{"nodes":[node(3, "OPEN", "me/shop")]},
            "b1":{"nodes":[node(4, "OPEN", "you/shop")]},
            "b2":{"nodes":[node(5, "OPEN", "Me/Shop")]},
        }}}));
        let found = |id: &str| answer.find(&clues[id]).map(PrLink::label);
        assert_eq!(found("merged").as_deref(), Some("PR 1 merged"));
        assert_eq!(found("closed"), None);
        assert_eq!(found("next").as_deref(), Some("PR 5"));
        assert_eq!(found("fork"), None);
    }
}
