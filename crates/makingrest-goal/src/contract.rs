//! The goal contract: what the run is for, the checks that decide when it is done, and
//! its budget in steps and wall clock time. There is no money budget.

use crate::requirements::{Proof, Requirement, RequirementKind, derive_requirements};
use serde::{Deserialize, Serialize};
use std::fmt;

/// How a check is decided.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Verifier {
    /// Run a shell command in the working directory. It passes when it exits with
    /// `expect_exit`, which is 0 unless the contract says otherwise.
    Command {
        command: String,
        #[serde(default)]
        expect_exit: i32,
    },
    /// Look at the screen, or at an image file, and decide whether it shows something.
    ///
    /// The frame comes from `image` when that is set (a PNG path, relative to the working
    /// directory), or else from a capture of the approved window whose title contains
    /// `window`, or the front most approved window. With `reference_image`, the frame is
    /// compared with that PNG and passes when at most `threshold` of its pixels differ
    /// (default 0.01, so 1 percent). A judge model that takes images reads `description`
    /// and decides too, when `judge` is true or there is no reference. Every part that is
    /// set up has to pass.
    Visual {
        description: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference_image: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        threshold: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        judge: Option<bool>,
        /// Compare pixels with the reference. On unless set to false. Visual goal images
        /// turn it off, because a mockup is rarely a pixel match of the real screen, and
        /// let the judge compare the two images instead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pixel_compare: Option<bool>,
    },
    /// A person confirms it. Not built yet.
    Manual,
}

impl Verifier {
    pub fn describe(&self) -> String {
        match self {
            Verifier::Command {
                command,
                expect_exit,
            } => format!("`{command}` exits with {expect_exit}"),
            Verifier::Visual {
                description,
                image,
                window,
                ..
            } => match (image, window) {
                (Some(image), _) => format!("{image} shows {description}"),
                (None, Some(window)) => format!("the \"{window}\" window shows {description}"),
                (None, None) => format!("the screen shows {description}"),
            },
            Verifier::Manual => "a person confirms it".into(),
        }
    }
}

/// One check in the contract. Ids start at 1 and follow the order in the contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Criterion {
    pub id: u32,
    pub description: String,
    pub verifier: Verifier,
}

impl Criterion {
    /// Decides this check another way. A description someone wrote is kept; one made from
    /// the old verifier is made again from the new one.
    pub fn replace(&mut self, verifier: Verifier) {
        if self.description == self.verifier.describe() {
            self.description = verifier.describe();
        }
        self.verifier = verifier;
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalContract {
    pub goal: String,
    pub criteria: Vec<Criterion>,
    /// What the goal asks for, each with how it is proven (see `requirements`). Checks are
    /// evidence for these. Empty in contracts from before the ledger, and until the run
    /// is set up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requirements: Vec<Requirement>,
    /// Model calls allowed across every session of the run.
    pub max_steps: u32,
    /// Wall clock seconds allowed across every session of the run. Time between a kill
    /// and a resume does not count.
    pub max_wall_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractError {
    Invalid(String),
    /// The check kind exists in the format but is not built yet.
    Unsupported(String),
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ContractError::Invalid(m) => write!(f, "invalid goal contract: {m}"),
            ContractError::Unsupported(m) => write!(f, "not supported yet: {m}"),
        }
    }
}

impl std::error::Error for ContractError {}

/// The shape of a goal file. Budgets come from the command line.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalFile {
    goal: String,
    #[serde(default)]
    criteria: Vec<FileCriterion>,
    /// Replaces the requirements read from the goal's words.
    #[serde(default)]
    requirements: Vec<FileRequirement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRequirement {
    text: String,
    #[serde(default)]
    kind: Option<RequirementKind>,
    proof: Proof,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCriterion {
    #[serde(default)]
    description: Option<String>,
    verify: Verifier,
}

impl GoalContract {
    pub fn new(goal: impl Into<String>, max_steps: u32, max_wall_secs: u64) -> Self {
        Self {
            goal: goal.into(),
            criteria: Vec::new(),
            requirements: Vec::new(),
            max_steps,
            max_wall_secs,
        }
    }

    /// Adds a check and returns its id.
    pub fn add(&mut self, description: Option<String>, verifier: Verifier) -> u32 {
        let id = self.criteria.len() as u32 + 1;
        let description = description.unwrap_or_else(|| verifier.describe());
        self.criteria.push(Criterion {
            id,
            description,
            verifier,
        });
        id
    }

    /// Fills in the requirements from the goal's words when it has none yet. Returns
    /// whether it did.
    pub fn ensure_requirements(&mut self) -> bool {
        if !self.requirements.is_empty() {
            return false;
        }
        self.requirements = derive_requirements(&self.goal);
        !self.requirements.is_empty()
    }

    /// Adds a visual check of the front most approved window, judged by a model.
    pub fn add_visual(&mut self, description: impl Into<String>) -> u32 {
        self.add(
            None,
            Verifier::Visual {
                description: description.into(),
                reference_image: None,
                window: None,
                image: None,
                threshold: None,
                judge: None,
                pixel_compare: None,
            },
        )
    }

    /// Whether any check looks at the screen rather than at a file.
    pub fn needs_screen(&self) -> bool {
        self.criteria
            .iter()
            .any(|c| matches!(&c.verifier, Verifier::Visual { image: None, .. }))
    }

    /// Adds a command check that must exit with `expect_exit`.
    pub fn add_command(&mut self, command: impl Into<String>, expect_exit: i32) -> u32 {
        self.add(
            None,
            Verifier::Command {
                command: command.into(),
                expect_exit,
            },
        )
    }

    /// Reads a goal file such as
    /// `{"goal": "...", "criteria": [{"verify": {"kind": "command", "command": "cargo test"}}]}`.
    pub fn from_json(
        text: &str,
        max_steps: u32,
        max_wall_secs: u64,
    ) -> Result<Self, ContractError> {
        let file: GoalFile =
            serde_json::from_str(text).map_err(|e| ContractError::Invalid(e.to_string()))?;
        let mut contract = Self::new(file.goal, max_steps, max_wall_secs);
        for criterion in file.criteria {
            contract.add(criterion.description, criterion.verify);
        }
        for (index, wanted) in file.requirements.into_iter().enumerate() {
            contract.requirements.push(Requirement {
                id: index as u32 + 1,
                text: wanted.text,
                kind: wanted.kind.unwrap_or(RequirementKind::Deliverable),
                proof: wanted.proof,
            });
        }
        Ok(contract)
    }

    /// Checks the contract can be run in this version.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.goal.trim().is_empty() {
            return Err(ContractError::Invalid("the goal is empty".into()));
        }
        if let Some(blank) = self.requirements.iter().find(|r| r.text.trim().is_empty()) {
            return Err(ContractError::Invalid(format!(
                "requirement {} has no text",
                blank.id
            )));
        }
        for criterion in &self.criteria {
            match &criterion.verifier {
                Verifier::Command { command, .. } if command.trim().is_empty() => {
                    return Err(ContractError::Invalid(format!(
                        "check {} has an empty command",
                        criterion.id
                    )));
                }
                Verifier::Command { .. } => {}
                Verifier::Visual {
                    description,
                    reference_image,
                    threshold,
                    judge,
                    ..
                } => {
                    if description.trim().is_empty() && reference_image.is_none() {
                        return Err(ContractError::Invalid(format!(
                            "check {} is a visual check with neither a description nor a reference image",
                            criterion.id
                        )));
                    }
                    if description.trim().is_empty() && *judge == Some(true) {
                        return Err(ContractError::Invalid(format!(
                            "check {} asks a judge but gives it no description",
                            criterion.id
                        )));
                    }
                    if let Some(t) = threshold
                        && !(0.0..=1.0).contains(t)
                    {
                        return Err(ContractError::Invalid(format!(
                            "check {} has threshold {t}. It is a share of pixels from 0 to 1, such as 0.01",
                            criterion.id
                        )));
                    }
                }
                Verifier::Manual => {
                    return Err(ContractError::Unsupported(format!(
                        "check {} is a manual check. Manual checks are not built yet",
                        criterion.id
                    )));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_checks_get_ids_and_descriptions() {
        let mut contract = GoalContract::new("make the tests pass", 50, 1800);
        assert_eq!(contract.add_command("cargo test", 0), 1);
        assert_eq!(contract.add_command("cargo clippy", 0), 2);
        assert_eq!(
            contract.criteria[0].description,
            "`cargo test` exits with 0"
        );
        assert!(contract.validate().is_ok());
    }

    #[test]
    fn goal_files_parse_and_unsupported_checks_are_refused() {
        let text = r#"{"goal": "ship it", "criteria": [
            {"description": "tests pass", "verify": {"kind": "command", "command": "cargo test"}},
            {"verify": {"kind": "command", "command": "exit 3", "expect_exit": 3}}
        ]}"#;
        let contract = GoalContract::from_json(text, 10, 60).unwrap();
        assert_eq!(contract.criteria.len(), 2);
        assert_eq!(contract.criteria[0].description, "tests pass");
        assert_eq!(
            contract.criteria[1].verifier,
            Verifier::Command {
                command: "exit 3".into(),
                expect_exit: 3
            }
        );
        assert!(contract.validate().is_ok());

        let visual = r#"{"goal": "g", "criteria": [{"verify": {"kind": "visual", "description": "a blue button", "window": "Helper"}}]}"#;
        let contract = GoalContract::from_json(visual, 10, 60).unwrap();
        assert!(contract.validate().is_ok());
        assert!(contract.needs_screen());
        assert_eq!(
            contract.criteria[0].description,
            "the \"Helper\" window shows a blue button"
        );
        let file = r#"{"goal": "g", "criteria": [{"verify": {"kind": "visual", "description": "", "image": "out.png", "reference_image": "want.png", "threshold": 0.02}}]}"#;
        let contract = GoalContract::from_json(file, 10, 60).unwrap();
        assert!(contract.validate().is_ok());
        assert!(!contract.needs_screen());
        let bad = r#"{"goal": "g", "criteria": [{"verify": {"kind": "visual", "description": "x", "threshold": 5}}]}"#;
        assert!(
            GoalContract::from_json(bad, 1, 1)
                .unwrap()
                .validate()
                .is_err()
        );
        let empty =
            r#"{"goal": "g", "criteria": [{"verify": {"kind": "visual", "description": " "}}]}"#;
        assert!(
            GoalContract::from_json(empty, 1, 1)
                .unwrap()
                .validate()
                .is_err()
        );
        let manual = r#"{"goal": "g", "criteria": [{"verify": {"kind": "manual"}}]}"#;
        assert!(matches!(
            GoalContract::from_json(manual, 1, 1).unwrap().validate(),
            Err(ContractError::Unsupported(_))
        ));
        assert!(GoalContract::from_json(r#"{"goal": "g", "extra": 1}"#, 1, 1).is_err());
        assert!(GoalContract::new("  ", 1, 1).validate().is_err());
    }

    #[test]
    fn requirements_come_from_the_goal_file_or_else_from_the_goal() {
        let text = r#"{"goal": "ship it", "requirements": [
            {"text": "runs on the real server", "proof": "live_test"},
            {"text": "no new warnings", "kind": "constraint", "proof": "command"}
        ]}"#;
        let mut contract = GoalContract::from_json(text, 10, 60).unwrap();
        assert_eq!(contract.requirements.len(), 2);
        assert_eq!(contract.requirements[1].id, 2);
        assert_eq!(contract.requirements[1].kind, RequirementKind::Constraint);
        // What the person wrote is kept.
        assert!(!contract.ensure_requirements());
        assert_eq!(contract.requirements[0].proof, Proof::LiveTest);
        contract.requirements[0].text = " ".into();
        assert!(contract.validate().is_err());

        let mut contract = GoalContract::new("create done.txt", 5, 60);
        assert!(contract.ensure_requirements());
        assert_eq!(contract.requirements[0].text, "create done.txt");
        // A contract stored before the ledger still reads.
        let old = r#"{"goal": "g", "criteria": [], "max_steps": 5, "max_wall_secs": 60}"#;
        let old: GoalContract = serde_json::from_str(old).unwrap();
        assert!(old.requirements.is_empty());
    }

    #[test]
    fn contracts_round_trip_through_json() {
        let mut contract = GoalContract::new("g", 5, 60);
        contract.add_command("cargo test", 0);
        let json = serde_json::to_string(&contract).unwrap();
        let back: GoalContract = serde_json::from_str(&json).unwrap();
        assert_eq!(back, contract);
    }
}
