-- A rule can skip a repository and all clones whose main remote is that repository.
CREATE TABLE repo_rule_exceptions (
    rule_id INTEGER NOT NULL REFERENCES rules(id) ON DELETE CASCADE,
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    PRIMARY KEY (rule_id, repo_id)
);
