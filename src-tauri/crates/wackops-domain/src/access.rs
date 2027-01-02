//! What roles allow and who has them.

/// What a role or a binding says about access rights.
#[derive(Debug, Clone, PartialEq)]
pub enum AccessFacts {
    Role(Vec<AccessRule>),
    Binding {
        role_kind: String,
        role_name: String,
        subjects: Vec<AccessSubject>,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccessRule {
    pub verbs: Vec<String>,
    /// The core group is an empty text.
    pub groups: Vec<String>,
    pub resources: Vec<String>,
    /// The rule is only for objects with these names, if there are any.
    pub names: Vec<String>,
    pub urls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccessSubject {
    pub kind: String,
    pub name: String,
    pub namespace: Option<String>,
}

fn has(list: &[String], wanted: &str) -> bool {
    list.iter().any(|item| item == wanted || item == "*")
}

impl AccessRule {
    /// Whether it allows one of `verbs` on `resource`, such as `pods` or `pods/exec`.
    pub fn allows(&self, verbs: &[&str], group: &str, resource: &str) -> bool {
        let any_with_subresource = resource
            .split_once('/')
            .is_some_and(|(_, sub)| self.resources.contains(&format!("*/{sub}")));
        verbs.iter().any(|verb| has(&self.verbs, verb))
            && has(&self.groups, group)
            && (has(&self.resources, resource) || any_with_subresource)
    }
}
