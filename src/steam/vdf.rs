//! A small reader for Valve's text KeyValues files (`.acf`, `.vdf`): quoted keys
//! and values, `{ }` blocks, `//` comments and `\"` / `\\` escapes. Keys are
//! looked up case-insensitively, as Steam itself writes `Software` and
//! `software` in different files.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vdf {
    Value(String),
    Block(Vec<(String, Vdf)>),
}

impl Vdf {
    /// Parses a whole file; malformed tails are dropped rather than failing.
    pub fn parse(text: &str) -> Vdf {
        let tokens = tokenize(text);
        let mut pos = 0;
        Vdf::Block(parse_block(&tokens, &mut pos))
    }

    /// The child under `key`, ignoring case.
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Block(entries) => entries
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v),
            Vdf::Value(_) => None,
        }
    }

    /// Follows a path of keys, ignoring case.
    pub fn path(&self, keys: &[&str]) -> Option<&Vdf> {
        keys.iter().try_fold(self, |node, key| node.get(key))
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Vdf::Value(v) => Some(v),
            Vdf::Block(_) => None,
        }
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.str(key)?.trim().parse().ok()
    }

    pub fn u64(&self, key: &str) -> Option<u64> {
        self.str(key)?.trim().parse().ok()
    }

    /// The `(key, child)` pairs of a block; empty for a value.
    pub fn entries(&self) -> &[(String, Vdf)] {
        match self {
            Vdf::Block(entries) => entries,
            Vdf::Value(_) => &[],
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Text(String),
    Open,
    Close,
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => out.push(Token::Open),
            '}' => out.push(Token::Close),
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(other) => s.push(other),
                            None => {}
                        },
                        other => s.push(other),
                    }
                }
                out.push(Token::Text(s));
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() => {}
            other => {
                // Unquoted token (rare, but valid KeyValues).
                let mut s = String::from(other);
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() || c == '{' || c == '}' || c == '"' {
                        break;
                    }
                    if c == '/' {
                        let mut lookahead = chars.clone();
                        lookahead.next();
                        if lookahead.peek() == Some(&'/') {
                            break;
                        }
                    }
                    s.push(c);
                    chars.next();
                }
                out.push(Token::Text(s));
            }
        }
    }
    out
}

fn parse_block(tokens: &[Token], pos: &mut usize) -> Vec<(String, Vdf)> {
    let mut entries = Vec::new();
    while let Some(token) = tokens.get(*pos) {
        *pos += 1;
        let key = match token {
            Token::Close => return entries,
            Token::Open => continue,
            Token::Text(key) => key.clone(),
        };
        match tokens.get(*pos) {
            Some(Token::Open) => {
                *pos += 1;
                entries.push((key, Vdf::Block(parse_block(tokens, pos))));
            }
            Some(Token::Text(value)) => {
                *pos += 1;
                entries.push((key, Vdf::Value(value.clone())));
            }
            Some(Token::Close) | None => return entries,
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_blocks_comments_and_escapes() {
        let text = r#"
// header comment
"AppState"
{
	"appid"		"294100"
	"UserConfig"
	{
		"BetaKey"		"unstable"
	}
	"LaunchOptions"		"\"/opt/x y\" --flag %command%"
}
"#;
        let root = Vdf::parse(text);
        let app = root.get("appstate").unwrap();
        assert_eq!(app.int("appid"), Some(294100));
        assert_eq!(app.path(&["userconfig", "betakey"]), Some(&Vdf::Value("unstable".into())));
        assert_eq!(
            app.str("LaunchOptions"),
            Some(r#""/opt/x y" --flag %command%"#)
        );
        assert!(app.get("missing").is_none());
    }

    #[test]
    fn tolerates_truncated_files() {
        let root = Vdf::parse("\"A\"\n{\n\"b\" \"1\"\n\"c\"\n{\n");
        assert_eq!(root.path(&["A"]).unwrap().int("b"), Some(1));
        assert_eq!(root.path(&["A"]).unwrap().u64("b"), Some(1));
    }

    #[test]
    fn stops_unquoted_token_before_inline_comment() {
        let root = Vdf::parse("\"A\" { b 42//trailing comment\n c \"ok//keep\" }");
        let a = root.get("A").unwrap();
        assert_eq!(a.u64("b"), Some(42));
        assert_eq!(a.str("c"), Some("ok//keep"));
    }

    #[test]
    fn fuzz_random_keyvalues_never_panics() {
        const ALPHABET: &[char] = &['"', '{', '}', '/', '\\', ' ', '\t', '\n', 'a', '1', '_'];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };
        for _ in 0..400 {
            let len = (next() % 128) as usize;
            let s: String = (0..len)
                .map(|_| ALPHABET[(next() as usize) % ALPHABET.len()])
                .collect();
            let _ = Vdf::parse(&s);
        }
    }
}
