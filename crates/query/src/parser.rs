//! Query parser for SQL-like DSL with AI extensions
//!
//! Supports queries like:
//! - SELECT * FROM memories WHERE scope = 'private'
//! - SELECT * FROM memories WHERE scope IN ('private', 'team') AND NOT deleted = true
//! - SELECT * FROM memories WHERE (topic = 'a' OR topic = 'b') ORDER BY created_at DESC LIMIT 5
//! - SELECT * FROM memories WHERE SIMILAR_TO(content, 'budget', threshold=0.8)
//! - FOLLOW 'related_to' FROM memory_id DEPTH 3 DIRECTION BOTH
//!
//! WHERE takes a boolean expression: conditions combined with AND, OR and NOT (NOT binds
//! tightest, then AND, then OR) and grouped with parentheses. Anything left over after a
//! complete query is an error.

use serde::{Deserialize, Serialize};

use aidb_core::MemoryId;

use crate::error::{QueryError, QueryResult};

/// Parsed query representation
#[derive(Debug, Clone)]
pub enum Query {
    /// SELECT query for memories
    Select(SelectQuery),
    /// Graph traversal query
    Follow(FollowQuery),
}

/// SELECT query
#[derive(Debug, Clone)]
pub struct SelectQuery {
    /// Columns to select (* for all)
    pub columns: Vec<String>,
    /// WHERE conditions
    pub conditions: Vec<Condition>,
    /// ORDER BY clause
    pub order_by: Option<OrderBy>,
    /// LIMIT
    pub limit: Option<usize>,
    /// OFFSET
    pub offset: Option<usize>,
}

/// FOLLOW query for graph traversal
#[derive(Debug, Clone)]
pub struct FollowQuery {
    /// Relation type to follow
    pub relation_type: String,
    /// Starting memory ID
    pub start_id: MemoryId,
    /// Maximum depth
    pub max_depth: usize,
    /// Direction
    pub direction: FollowDirection,
    /// Filter conditions on traversed nodes
    pub conditions: Vec<Condition>,
}

/// Direction for FOLLOW queries
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FollowDirection {
    #[default]
    Outgoing,
    Incoming,
    Both,
}

/// Query condition
#[derive(Debug, Clone)]
pub enum Condition {
    /// Equality: field = value
    Equals { field: String, value: Value },
    /// Not equals: field != value
    NotEquals { field: String, value: Value },
    /// In list: field IN (values)
    In { field: String, values: Vec<Value> },
    /// Like pattern: field LIKE pattern
    Like { field: String, pattern: String },
    /// Vector similarity: SIMILAR_TO(field, query, threshold)
    SimilarTo {
        field: String,
        query: String,
        threshold: f32,
    },
    /// Contains text: CONTAINS(field, text)
    Contains { field: String, text: String },
    /// Comparison: field > value, field < value, etc.
    Compare {
        field: String,
        op: CompareOp,
        value: Value,
    },
    /// AND of conditions
    And(Vec<Condition>),
    /// OR of conditions
    Or(Vec<Condition>),
    /// NOT condition
    Not(Box<Condition>),
}

/// Comparison operators
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    Lt,
    Le,
    Gt,
    Ge,
}

/// Value types in queries
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Value {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
    Uuid(uuid::Uuid),
}

impl Value {
    pub fn as_string(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_float(&self) -> Option<f64> {
        match self {
            Value::Float(f) => Some(*f),
            Value::Int(i) => Some(*i as f64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

/// ORDER BY clause
#[derive(Debug, Clone)]
pub struct OrderBy {
    pub field: String,
    pub descending: bool,
}

/// Largest accepted LIMIT
pub const MAX_LIMIT: usize = 10_000;
/// Largest accepted OFFSET
pub const MAX_OFFSET: usize = 1_000_000;
/// Largest accepted FOLLOW ... DEPTH
pub const MAX_DEPTH: usize = 10;

/// Simple recursive descent parser
pub struct QueryParser {
    input: Vec<char>,
    pos: usize,
}

impl QueryParser {
    pub fn new(input: &str) -> Self {
        Self {
            input: input.chars().collect(),
            pos: 0,
        }
    }

    /// Parse the query
    pub fn parse(&mut self) -> QueryResult<Query> {
        self.skip_whitespace();

        let keyword = self.parse_keyword()?;
        match keyword.to_uppercase().as_str() {
            "SELECT" => Ok(Query::Select(self.parse_select()?)),
            "FOLLOW" => Ok(Query::Follow(self.parse_follow()?)),
            _ => Err(QueryError::syntax(format!(
                "Expected SELECT or FOLLOW, got: {}",
                keyword
            ))),
        }
    }

    fn parse_select(&mut self) -> QueryResult<SelectQuery> {
        self.skip_whitespace();

        // Parse columns
        let columns = self.parse_columns()?;

        // Expect FROM
        self.skip_whitespace();
        let from = self.parse_keyword()?;
        if from.to_uppercase() != "FROM" {
            return Err(QueryError::syntax(format!("Expected FROM, got: {}", from)));
        }

        // Parse table (should be "memories")
        self.skip_whitespace();
        let table = self.parse_identifier()?;
        if table.to_lowercase() != "memories" {
            return Err(QueryError::syntax(format!(
                "Unknown table: {}. Only 'memories' is supported",
                table
            )));
        }

        let mut query = SelectQuery {
            columns,
            conditions: Vec::new(),
            order_by: None,
            limit: None,
            offset: None,
        };

        // Parse optional clauses
        loop {
            self.skip_whitespace();
            if self.is_eof() {
                break;
            }

            let keyword = self.peek_keyword();
            match keyword.to_uppercase().as_str() {
                "WHERE" => {
                    self.parse_keyword()?;
                    let expression = self.parse_expression()?;
                    query.conditions.extend(flatten_and(expression));
                }
                "ORDER" => {
                    self.parse_keyword()?;
                    self.skip_whitespace();
                    let by = self.parse_keyword()?;
                    if by.to_uppercase() != "BY" {
                        return Err(QueryError::syntax("Expected BY after ORDER"));
                    }
                    query.order_by = Some(self.parse_order_by()?);
                }
                "LIMIT" => {
                    self.parse_keyword()?;
                    self.skip_whitespace();
                    query.limit = Some(self.parse_count("LIMIT", MAX_LIMIT)?);
                }
                "OFFSET" => {
                    self.parse_keyword()?;
                    self.skip_whitespace();
                    query.offset = Some(self.parse_count("OFFSET", MAX_OFFSET)?);
                }
                _ => break,
            }
        }

        self.expect_end()?;
        Ok(query)
    }

    fn parse_follow(&mut self) -> QueryResult<FollowQuery> {
        self.skip_whitespace();

        // Parse relation type (quoted string)
        let relation_type = self.parse_string_literal()?;

        // Expect FROM
        self.skip_whitespace();
        let from = self.parse_keyword()?;
        if from.to_uppercase() != "FROM" {
            return Err(QueryError::syntax(format!("Expected FROM, got: {}", from)));
        }

        // Parse start ID
        self.skip_whitespace();
        let start_id_str = self.parse_identifier()?;
        let start_id = uuid::Uuid::parse_str(&start_id_str)
            .map(MemoryId)
            .map_err(|_| QueryError::syntax(format!("Invalid UUID: {}", start_id_str)))?;

        let mut query = FollowQuery {
            relation_type,
            start_id,
            max_depth: 3,
            direction: FollowDirection::Outgoing,
            conditions: Vec::new(),
        };

        // Parse optional clauses
        loop {
            self.skip_whitespace();
            if self.is_eof() {
                break;
            }

            let keyword = self.peek_keyword();
            match keyword.to_uppercase().as_str() {
                "DEPTH" => {
                    self.parse_keyword()?;
                    self.skip_whitespace();
                    query.max_depth = self.parse_count("DEPTH", MAX_DEPTH)?;
                }
                "DIRECTION" => {
                    self.parse_keyword()?;
                    self.skip_whitespace();
                    let dir = self.parse_keyword()?;
                    query.direction = match dir.to_uppercase().as_str() {
                        "OUTGOING" | "OUT" => FollowDirection::Outgoing,
                        "INCOMING" | "IN" => FollowDirection::Incoming,
                        "BOTH" => FollowDirection::Both,
                        _ => return Err(QueryError::syntax(format!("Unknown direction: {}", dir))),
                    };
                }
                "WHERE" => {
                    self.parse_keyword()?;
                    let expression = self.parse_expression()?;
                    query.conditions.extend(flatten_and(expression));
                }
                _ => break,
            }
        }

        self.expect_end()?;
        Ok(query)
    }

    /// Fail on anything left after a complete query (one trailing `;` is allowed)
    fn expect_end(&mut self) -> QueryResult<()> {
        self.skip_whitespace();
        if self.peek() == Some(';') {
            self.advance();
            self.skip_whitespace();
        }
        if self.is_eof() {
            return Ok(());
        }
        let rest: String = self.input[self.pos..].iter().take(30).collect();
        Err(QueryError::parse(
            self.pos,
            format!("Unexpected input: '{}'", rest),
        ))
    }

    /// expression := and_expression ( OR and_expression )*
    fn parse_expression(&mut self) -> QueryResult<Condition> {
        let mut terms = vec![self.parse_and_expression()?];
        loop {
            self.skip_whitespace();
            if !self.peek_keyword().eq_ignore_ascii_case("OR") {
                break;
            }
            self.parse_keyword()?;
            terms.push(self.parse_and_expression()?);
        }
        Ok(if terms.len() == 1 {
            terms.remove(0)
        } else {
            Condition::Or(terms)
        })
    }

    /// and_expression := not_expression ( AND not_expression )*
    fn parse_and_expression(&mut self) -> QueryResult<Condition> {
        let mut terms = vec![self.parse_not_expression()?];
        loop {
            self.skip_whitespace();
            if !self.peek_keyword().eq_ignore_ascii_case("AND") {
                break;
            }
            self.parse_keyword()?;
            terms.push(self.parse_not_expression()?);
        }
        Ok(if terms.len() == 1 {
            terms.remove(0)
        } else {
            Condition::And(terms)
        })
    }

    /// not_expression := NOT not_expression | '(' expression ')' | condition
    fn parse_not_expression(&mut self) -> QueryResult<Condition> {
        self.skip_whitespace();
        if self.peek_keyword().eq_ignore_ascii_case("NOT") {
            self.parse_keyword()?;
            return Ok(Condition::Not(Box::new(self.parse_not_expression()?)));
        }
        if self.peek() == Some('(') {
            self.advance();
            let inner = self.parse_expression()?;
            self.skip_whitespace();
            self.expect(')')?;
            return Ok(inner);
        }
        self.parse_condition()
    }

    /// A parenthesized, comma-separated list of values: ('a', 'b', 3)
    fn parse_value_list(&mut self) -> QueryResult<Vec<Value>> {
        self.skip_whitespace();
        self.expect('(')?;
        let mut values = Vec::new();
        loop {
            self.skip_whitespace();
            values.push(self.parse_value()?);
            self.skip_whitespace();
            match self.peek() {
                Some(',') => self.advance(),
                Some(')') => {
                    self.advance();
                    return Ok(values);
                }
                _ => return Err(QueryError::parse(self.pos, "Expected ',' or ')' in list")),
            }
        }
    }

    fn parse_columns(&mut self) -> QueryResult<Vec<String>> {
        let mut columns = Vec::new();

        loop {
            self.skip_whitespace();
            if self.peek() == Some('*') {
                self.advance();
                columns.push("*".to_string());
            } else {
                columns.push(self.parse_identifier()?);
            }

            self.skip_whitespace();
            if self.peek() == Some(',') {
                self.advance();
            } else {
                break;
            }
        }

        Ok(columns)
    }

    fn parse_condition(&mut self) -> QueryResult<Condition> {
        self.skip_whitespace();

        // Check for function calls (SIMILAR_TO, CONTAINS, etc.)
        let first = self.parse_identifier()?;

        self.skip_whitespace();

        // Check if it's a function call
        if self.peek() == Some('(') {
            return self.parse_function_condition(&first);
        }

        // Otherwise it's a field comparison
        let field = first;

        // Parse operator
        self.skip_whitespace();
        let mut op = self.parse_operator()?.to_uppercase();

        // NOT IN (...), NOT LIKE '...'
        let mut negated = false;
        if op == "NOT" {
            self.skip_whitespace();
            op = self.parse_keyword()?.to_uppercase();
            if op != "IN" && op != "LIKE" {
                return Err(QueryError::syntax(format!(
                    "Expected IN or LIKE after NOT, got: {}",
                    op
                )));
            }
            negated = true;
        }
        if op == "IN" {
            let values = self.parse_value_list()?;
            let condition = Condition::In { field, values };
            return Ok(if negated {
                Condition::Not(Box::new(condition))
            } else {
                condition
            });
        }

        // Parse value
        self.skip_whitespace();
        let value = self.parse_value()?;

        if op == "LIKE" {
            let pattern = value
                .as_string()
                .ok_or_else(|| QueryError::syntax("LIKE requires string pattern"))?
                .to_string();
            let condition = Condition::Like { field, pattern };
            return Ok(if negated {
                Condition::Not(Box::new(condition))
            } else {
                condition
            });
        }

        match op.as_str() {
            "=" => Ok(Condition::Equals { field, value }),
            "!=" | "<>" => Ok(Condition::NotEquals { field, value }),
            ">" => Ok(Condition::Compare {
                field,
                op: CompareOp::Gt,
                value,
            }),
            ">=" => Ok(Condition::Compare {
                field,
                op: CompareOp::Ge,
                value,
            }),
            "<" => Ok(Condition::Compare {
                field,
                op: CompareOp::Lt,
                value,
            }),
            "<=" => Ok(Condition::Compare {
                field,
                op: CompareOp::Le,
                value,
            }),
            _ => Err(QueryError::syntax(format!("Unknown operator: {}", op))),
        }
    }

    fn parse_function_condition(&mut self, func_name: &str) -> QueryResult<Condition> {
        // Consume '('
        self.expect('(')?;
        self.skip_whitespace();

        match func_name.to_uppercase().as_str() {
            "SIMILAR_TO" => {
                // SIMILAR_TO(field, query, threshold)
                let field = self.parse_identifier()?;
                self.skip_whitespace();
                self.expect(',')?;
                self.skip_whitespace();
                let query = self.parse_string_literal()?;
                self.skip_whitespace();

                // Optional third argument: 0.8 or threshold=0.8
                let threshold = if self.peek() == Some(',') {
                    self.expect(',')?;
                    self.skip_whitespace();
                    if self.peek_keyword().eq_ignore_ascii_case("threshold") {
                        self.parse_keyword()?;
                        self.skip_whitespace();
                        self.expect('=')?;
                        self.skip_whitespace();
                    }
                    let threshold = self.parse_float()? as f32;
                    if !(0.0..=1.0).contains(&threshold) {
                        return Err(QueryError::syntax(format!(
                            "SIMILAR_TO threshold must be between 0 and 1, got {}",
                            threshold
                        )));
                    }
                    threshold
                } else {
                    0.7 // default threshold
                };

                self.skip_whitespace();
                self.expect(')')?;

                Ok(Condition::SimilarTo {
                    field,
                    query,
                    threshold,
                })
            }
            "CONTAINS" => {
                // CONTAINS(field, text)
                let field = self.parse_identifier()?;
                self.skip_whitespace();
                self.expect(',')?;
                self.skip_whitespace();
                let text = self.parse_string_literal()?;
                self.skip_whitespace();
                self.expect(')')?;

                Ok(Condition::Contains { field, text })
            }
            _ => Err(QueryError::unknown_function(func_name)),
        }
    }

    fn parse_order_by(&mut self) -> QueryResult<OrderBy> {
        self.skip_whitespace();
        let field = self.parse_identifier()?;

        self.skip_whitespace();
        let descending = if !self.is_eof() {
            let dir = self.peek_keyword();
            match dir.to_uppercase().as_str() {
                "DESC" => {
                    self.parse_keyword()?;
                    true
                }
                "ASC" => {
                    self.parse_keyword()?;
                    false
                }
                _ => false,
            }
        } else {
            false
        };

        Ok(OrderBy { field, descending })
    }

    fn parse_value(&mut self) -> QueryResult<Value> {
        self.skip_whitespace();

        match self.peek() {
            Some('\'') | Some('"') => Ok(Value::String(self.parse_string_literal()?)),
            Some(c) if c.is_ascii_digit() || c == '-' => {
                let num_str = self.parse_number_string()?;
                if num_str.contains('.') {
                    Ok(Value::Float(num_str.parse().map_err(|_| {
                        QueryError::syntax(format!("Invalid float: {}", num_str))
                    })?))
                } else {
                    Ok(Value::Int(num_str.parse().map_err(|_| {
                        QueryError::syntax(format!("Invalid int: {}", num_str))
                    })?))
                }
            }
            Some(_) => {
                let ident = self.parse_identifier()?;
                match ident.to_uppercase().as_str() {
                    "TRUE" => Ok(Value::Bool(true)),
                    "FALSE" => Ok(Value::Bool(false)),
                    "NULL" => Ok(Value::Null),
                    _ => Ok(Value::String(ident)),
                }
            }
            None => Err(QueryError::parse(self.pos, "Unexpected end of input")),
        }
    }

    fn parse_identifier(&mut self) -> QueryResult<String> {
        let mut ident = String::new();

        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                ident.push(c);
                self.advance();
            } else {
                break;
            }
        }

        if ident.is_empty() {
            Err(QueryError::parse(self.pos, "Expected identifier"))
        } else {
            Ok(ident)
        }
    }

    fn parse_keyword(&mut self) -> QueryResult<String> {
        self.parse_identifier()
    }

    fn peek_keyword(&self) -> String {
        let mut pos = self.pos;
        let mut keyword = String::new();

        while pos < self.input.len() {
            let c = self.input[pos];
            if c.is_alphanumeric() || c == '_' {
                keyword.push(c);
                pos += 1;
            } else {
                break;
            }
        }

        keyword
    }

    fn parse_string_literal(&mut self) -> QueryResult<String> {
        let quote = self
            .peek()
            .ok_or_else(|| QueryError::parse(self.pos, "Expected string"))?;
        if quote != '\'' && quote != '"' {
            return Err(QueryError::parse(self.pos, "Expected quote"));
        }
        self.advance();

        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c == quote {
                self.advance();
                return Ok(s);
            } else if c == '\\' {
                self.advance();
                if let Some(escaped) = self.peek() {
                    s.push(escaped);
                    self.advance();
                }
            } else {
                s.push(c);
                self.advance();
            }
        }

        Err(QueryError::parse(self.pos, "Unterminated string"))
    }

    fn parse_operator(&mut self) -> QueryResult<String> {
        let mut op = String::new();

        // Try multi-char operators first
        while let Some(c) = self.peek() {
            if c == '=' || c == '!' || c == '<' || c == '>' {
                op.push(c);
                self.advance();
            } else {
                break;
            }
        }

        if !op.is_empty() {
            return Ok(op);
        }

        // Try keyword operators
        let keyword = self.parse_keyword()?;
        Ok(keyword)
    }

    fn parse_int(&mut self) -> QueryResult<i64> {
        let s = self.parse_number_string()?;
        s.parse()
            .map_err(|_| QueryError::syntax(format!("Invalid integer: {}", s)))
    }

    /// Parse a count between 0 and `max`. A plain `as usize` would turn -1 into
    /// usize::MAX, which later overflows limit arithmetic.
    fn parse_count(&mut self, what: &str, max: usize) -> QueryResult<usize> {
        let n = self.parse_int()?;
        match usize::try_from(n) {
            Ok(count) if count <= max => Ok(count),
            _ => Err(QueryError::invalid_argument(format!(
                "{} must be between 0 and {}, got {}",
                what, max, n
            ))),
        }
    }

    fn parse_float(&mut self) -> QueryResult<f64> {
        let s = self.parse_number_string()?;
        s.parse()
            .map_err(|_| QueryError::syntax(format!("Invalid float: {}", s)))
    }

    fn parse_number_string(&mut self) -> QueryResult<String> {
        let mut s = String::new();

        if self.peek() == Some('-') {
            s.push('-');
            self.advance();
        }

        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '.' {
                s.push(c);
                self.advance();
            } else {
                break;
            }
        }

        if s.is_empty() || s == "-" {
            Err(QueryError::parse(self.pos, "Expected number"))
        } else {
            Ok(s)
        }
    }

    fn expect(&mut self, expected: char) -> QueryResult<()> {
        match self.peek() {
            Some(c) if c == expected => {
                self.advance();
                Ok(())
            }
            Some(c) => Err(QueryError::parse(
                self.pos,
                format!("Expected '{}', got '{}'", expected, c),
            )),
            None => Err(QueryError::parse(
                self.pos,
                format!("Expected '{}', got end of input", expected),
            )),
        }
    }

    fn peek(&self) -> Option<char> {
        self.input.get(self.pos).copied()
    }

    fn advance(&mut self) {
        self.pos += 1;
    }

    fn skip_whitespace(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.advance();
            } else {
                break;
            }
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.input.len()
    }
}

/// Split a top-level AND into its terms, so each can be planned on its own
fn flatten_and(condition: Condition) -> Vec<Condition> {
    match condition {
        Condition::And(terms) => terms.into_iter().flat_map(flatten_and).collect(),
        other => vec![other],
    }
}

/// Parse a query string
pub fn parse(input: &str) -> QueryResult<Query> {
    let mut parser = QueryParser::new(input);
    parser.parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_select() {
        let query = parse("SELECT * FROM memories").unwrap();
        match query {
            Query::Select(q) => {
                assert_eq!(q.columns, vec!["*"]);
                assert!(q.conditions.is_empty());
            }
            _ => panic!("Expected SELECT"),
        }
    }

    #[test]
    fn test_parse_select_with_where() {
        let query = parse("SELECT * FROM memories WHERE scope = 'private'").unwrap();
        match query {
            Query::Select(q) => {
                assert_eq!(q.conditions.len(), 1);
                match &q.conditions[0] {
                    Condition::Equals { field, value } => {
                        assert_eq!(field, "scope");
                        assert_eq!(value.as_string(), Some("private"));
                    }
                    _ => panic!("Expected Equals condition"),
                }
            }
            _ => panic!("Expected SELECT"),
        }
    }

    #[test]
    fn test_parse_similar_to() {
        let query =
            parse("SELECT * FROM memories WHERE SIMILAR_TO(content, 'budget', 0.8)").unwrap();
        match query {
            Query::Select(q) => match &q.conditions[0] {
                Condition::SimilarTo {
                    field,
                    query,
                    threshold,
                } => {
                    assert_eq!(field, "content");
                    assert_eq!(query, "budget");
                    assert!((threshold - 0.8).abs() < 0.001);
                }
                _ => panic!("Expected SimilarTo condition"),
            },
            _ => panic!("Expected SELECT"),
        }
    }

    #[test]
    fn test_parse_limit_offset() {
        let query = parse("SELECT * FROM memories LIMIT 10 OFFSET 20").unwrap();
        match query {
            Query::Select(q) => {
                assert_eq!(q.limit, Some(10));
                assert_eq!(q.offset, Some(20));
            }
            _ => panic!("Expected SELECT"),
        }
    }

    fn select(query: &str) -> SelectQuery {
        match parse(query).unwrap() {
            Query::Select(q) => q,
            other => panic!("expected SELECT, got {:?}", other),
        }
    }

    #[test]
    fn test_parse_boolean_expressions() {
        let q = select(
            "SELECT * FROM memories WHERE a = 1 AND (b = 2 OR NOT c = 3) AND d IN ('x', 'y')",
        );
        assert_eq!(q.conditions.len(), 3, "top-level AND is flattened");
        match &q.conditions[1] {
            Condition::Or(terms) => {
                assert_eq!(terms.len(), 2);
                assert!(matches!(&terms[1], Condition::Not(_)));
            }
            other => panic!("expected OR, got {:?}", other),
        }
        match &q.conditions[2] {
            Condition::In { field, values } => {
                assert_eq!(field, "d");
                assert_eq!(values.len(), 2);
            }
            other => panic!("expected IN, got {:?}", other),
        }

        // AND binds tighter than OR
        let q = select("SELECT * FROM memories WHERE a = 1 OR b = 2 AND c = 3");
        match &q.conditions[..] {
            [Condition::Or(terms)] => assert!(matches!(&terms[1], Condition::And(_))),
            other => panic!("expected one OR, got {:?}", other),
        }

        let q = select("SELECT * FROM memories WHERE scope NOT IN ('org') AND topic NOT LIKE 'x%'");
        assert!(
            matches!(&q.conditions[0], Condition::Not(inner) if matches!(**inner, Condition::In { .. }))
        );
        assert!(
            matches!(&q.conditions[1], Condition::Not(inner) if matches!(**inner, Condition::Like { .. }))
        );
    }

    #[test]
    fn test_trailing_input_is_rejected() {
        for query in [
            "SELECT * FROM memories LIMIT 5 garbage",
            "SELECT * FROM memories WHERE a = 1 b = 2",
            "SELECT * FROM memories WHERE a = 1 )",
            "FOLLOW 'r' FROM 00000000-0000-0000-0000-000000000001 DEPTH 2 nonsense",
        ] {
            let err = parse(query).unwrap_err();
            assert!(err.to_string().contains("Unexpected"), "{}: {}", query, err);
        }
        assert!(parse("SELECT * FROM memories WHERE (a = 1").is_err());
        assert!(parse("SELECT * FROM memories WHERE a IN (1, 2").is_err());
        assert!(parse("SELECT * FROM memories LIMIT 5; extra").is_err());
        assert!(parse("SELECT * FROM memories LIMIT 5;;").is_err());
    }

    #[test]
    fn test_one_trailing_semicolon_is_accepted() {
        assert!(parse("SELECT * FROM memories LIMIT 5;").is_ok());
        assert!(parse("SELECT * FROM memories WHERE kind = 'odd' ; ").is_ok());
        let id = "00000000-0000-0000-0000-000000000001";
        assert!(parse(&format!("FOLLOW 'r' FROM {} DEPTH 2;", id)).is_ok());
    }

    #[test]
    fn test_counts_must_be_in_range() {
        let id = "00000000-0000-0000-0000-000000000001";
        for query in [
            "SELECT * FROM memories LIMIT -1".to_string(),
            "SELECT * FROM memories OFFSET -5".to_string(),
            format!("SELECT * FROM memories LIMIT {}", MAX_LIMIT + 1),
            format!("SELECT * FROM memories OFFSET {}", MAX_OFFSET + 1),
            "SELECT * FROM memories LIMIT 99999999999".to_string(),
            format!("FOLLOW 'r' FROM {} DEPTH -1", id),
            format!("FOLLOW 'r' FROM {} DEPTH {}", id, MAX_DEPTH + 1),
        ] {
            let err = parse(&query).unwrap_err();
            assert!(
                matches!(err, QueryError::InvalidArgument(_)),
                "{}: {:?}",
                query,
                err
            );
            assert!(err.to_string().contains("must be between 0 and"), "{}", err);
        }
        // Integers too large for i64 are a syntax error, never a wrapped count
        assert!(parse("SELECT * FROM memories LIMIT 99999999999999999999999").is_err());

        let at_max = format!(
            "SELECT * FROM memories LIMIT {} OFFSET {}",
            MAX_LIMIT, MAX_OFFSET
        );
        let q = select(&at_max);
        assert_eq!(q.limit, Some(MAX_LIMIT));
        assert_eq!(q.offset, Some(MAX_OFFSET));
        assert!(parse(&format!("FOLLOW 'r' FROM {} DEPTH {}", id, MAX_DEPTH)).is_ok());
        assert!(parse("SELECT * FROM memories LIMIT 0").is_ok());
    }

    #[test]
    fn test_parse_named_threshold() {
        let q =
            select("SELECT * FROM memories WHERE SIMILAR_TO(content, 'budget', threshold=0.85)");
        match &q.conditions[0] {
            Condition::SimilarTo { threshold, .. } => assert!((threshold - 0.85).abs() < 1e-6),
            other => panic!("expected SIMILAR_TO, got {:?}", other),
        }
        assert!(
            parse("SELECT * FROM memories WHERE SIMILAR_TO(content, 'b', threshold=2)").is_err()
        );
    }

    #[test]
    fn test_parse_order_by() {
        let query = parse("SELECT * FROM memories ORDER BY created_at DESC").unwrap();
        match query {
            Query::Select(q) => {
                let order = q.order_by.unwrap();
                assert_eq!(order.field, "created_at");
                assert!(order.descending);
            }
            _ => panic!("Expected SELECT"),
        }
    }
}
