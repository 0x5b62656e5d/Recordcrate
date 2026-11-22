use super::values;
use crate::Error;
use bson::{Bson, DateTime, Decimal128, Document, Regex, oid::ObjectId};
use std::str::{CharIndices, FromStr};

const CONTEXT: usize = 24;

pub struct Parser<'a> {
    pub position: usize,
    pub text: &'a str,
}

impl<'a> Parser<'a> {
    pub fn new(text: &'a str) -> Parser<'a> {
        Parser { position: 0, text }
    }

    pub fn rest(&self) -> &'a str {
        &self.text[self.position..]
    }

    pub fn space(&mut self) {
        loop {
            let rest: &str = self.rest();
            let trimmed: &str = rest.trim_start();
            self.position += rest.len() - trimmed.len();
            if trimmed.starts_with("//") {
                self.position += trimmed.find('\n').unwrap_or(trimmed.len());

                continue;
            }
            if let Some(comment) = trimmed.strip_prefix("/*") {
                self.position += 2 + comment.find("*/").map_or(comment.len(), |end| end + 2);

                continue;
            }

            break;
        }
    }

    pub fn peek(&mut self) -> Option<char> {
        self.space();

        self.rest().chars().next()
    }

    pub fn eat(&mut self, character: char) -> bool {
        if self.peek() != Some(character) {
            return false;
        }
        self.position += character.len_utf8();

        true
    }

    pub fn expect(&mut self, character: char) -> Result<(), Error> {
        if self.eat(character) {
            return Ok(());
        }

        Err(self.error(&format!("'{}'", character)))
    }

    pub fn error(&self, expected: &str) -> Error {
        let found: String = self.rest().chars().take(CONTEXT).collect();
        match found.is_empty() {
            true => format!("Expected {} at the end", expected).into(),
            false => format!("Expected {} at \"{}\"", expected, found).into(),
        }
    }

    pub fn word(&mut self) -> Option<&'a str> {
        self.space();
        let rest: &'a str = self.rest();
        let length: usize = rest
            .find(|character: char| {
                !(character.is_alphanumeric() || character == '_' || character == '$')
            })
            .unwrap_or(rest.len());
        if length == 0 {
            return None;
        }
        self.position += length;

        Some(&rest[..length])
    }

    pub fn finish(&mut self) -> Result<(), Error> {
        self.space();
        if self.position < self.text.len() {
            return Err(self.error("the end"));
        }

        Ok(())
    }

    pub fn arguments(&mut self) -> Result<Vec<Bson>, Error> {
        self.expect('(')?;
        let mut arguments: Vec<Bson> = Vec::new();
        while !self.eat(')') {
            arguments.push(self.value()?);
            if !self.eat(',') {
                self.expect(')')?;

                break;
            }
        }

        Ok(arguments)
    }

    pub fn value(&mut self) -> Result<Bson, Error> {
        match self.peek() {
            Some('{') => Ok(Bson::Document(self.document()?)),
            Some('[') => self.array(),
            Some(quote) if quote == '"' || quote == '\'' => Ok(Bson::String(self.string()?)),
            Some('/') => self.regex(),
            Some(character)
                if character == '-' || character == '.' || character.is_ascii_digit() =>
            {
                self.number()
            }
            _ => match self.word() {
                Some(word) => self.named(word),
                None => Err(self.error("a value")),
            },
        }
    }

    fn document(&mut self) -> Result<Document, Error> {
        self.expect('{')?;
        let mut document: Document = Document::new();
        while !self.eat('}') {
            let key: String = match self.peek() {
                Some(quote) if quote == '"' || quote == '\'' => self.string()?,
                _ => match self.word() {
                    Some(word) => word.to_string(),
                    None => return Err(self.error("a key")),
                },
            };
            self.expect(':')?;
            document.insert(key, self.value()?);
            if !self.eat(',') {
                self.expect('}')?;

                break;
            }
        }

        Ok(document)
    }

    fn array(&mut self) -> Result<Bson, Error> {
        self.expect('[')?;
        let mut items: Vec<Bson> = Vec::new();
        while !self.eat(']') {
            items.push(self.value()?);
            if !self.eat(',') {
                self.expect(']')?;

                break;
            }
        }

        Ok(Bson::Array(items))
    }

    fn string(&mut self) -> Result<String, Error> {
        let quote: char = self.rest().chars().next().unwrap_or('"');
        let start: usize = self.position;
        self.position += 1;
        let mut text: String = String::new();
        let mut characters: CharIndices<'_> = self.rest().char_indices();
        while let Some((index, character)) = characters.next() {
            if character == quote {
                self.position += index + 1;

                return Ok(text);
            }
            if character != '\\' {
                text.push(character);

                continue;
            }
            match characters.next() {
                Some((_, 'n')) => text.push('\n'),
                Some((_, 't')) => text.push('\t'),
                Some((_, 'r')) => text.push('\r'),
                Some((_, 'b')) => text.push('\u{8}'),
                Some((_, 'f')) => text.push('\u{c}'),
                Some((_, '0')) => text.push('\0'),
                Some((_, 'u')) => {
                    let digits: String = characters
                        .by_ref()
                        .take(4)
                        .map(|(_, digit)| digit)
                        .collect();
                    let code: Option<char> = u32::from_str_radix(&digits, 16)
                        .ok()
                        .and_then(char::from_u32);
                    match code {
                        Some(code) => text.push(code),
                        None => return Err(format!("Invalid escape \\u{}", digits).into()),
                    }
                }
                Some((_, escaped)) => text.push(escaped),
                None => break,
            }
        }
        self.position = start;

        Err(self.error("a closing quote"))
    }

    fn number(&mut self) -> Result<Bson, Error> {
        if self.rest().starts_with("-Infinity") {
            self.position += "-Infinity".len();

            return Ok(Bson::Double(f64::NEG_INFINITY));
        }

        let rest: &str = self.rest();
        let mut length: usize = usize::from(rest.starts_with('-'));
        let mut previous: char = ' ';
        for character in rest[length..].chars() {
            let lower: char = character.to_ascii_lowercase();
            let sign: bool = (lower == '+' || lower == '-') && previous == 'e';
            if !(lower.is_ascii_digit() || lower == '.' || lower == 'e' || sign) {
                break;
            }
            previous = lower;
            length += 1;
        }
        let text: &str = &rest[..length];
        let integer: Option<i64> = text.parse::<i64>().ok();
        let value: Bson = match integer {
            Some(number) => match i32::try_from(number) {
                Ok(small) => Bson::Int32(small),
                Err(_) => Bson::Int64(number),
            },
            None => match text.parse::<f64>() {
                Ok(number) => Bson::Double(number),
                Err(_) => return Err(self.error("a number")),
            },
        };
        self.position += length;

        Ok(value)
    }

    fn regex(&mut self) -> Result<Bson, Error> {
        self.position += 1;
        let rest: &str = self.rest();
        let mut escaped: bool = false;
        let mut class: bool = false;
        let mut end: Option<usize> = None;
        for (index, character) in rest.char_indices() {
            if escaped {
                escaped = false;

                continue;
            }
            match character {
                '\\' => escaped = true,
                '[' => class = true,
                ']' => class = false,
                '/' if !class => {
                    end = Some(index);

                    break;
                }
                '\n' => break,
                _ => {}
            }
        }
        let end: usize = match end {
            Some(end) => end,
            None => return Err("Unterminated regular expression".into()),
        };
        let pattern: &str = &rest[..end];
        self.position += end + 1;
        let flags: &str = self.word().unwrap_or_default();
        let mut options: Vec<char> = flags.chars().collect();
        options.sort_unstable();

        Ok(Bson::RegularExpression(Regex {
            options: options.into_iter().collect::<String>().try_into()?,
            pattern: pattern.try_into()?,
        }))
    }

    fn named(&mut self, word: &str) -> Result<Bson, Error> {
        match word {
            "true" => Ok(Bson::Boolean(true)),
            "false" => Ok(Bson::Boolean(false)),
            "null" | "undefined" => Ok(Bson::Null),
            "NaN" => Ok(Bson::Double(f64::NAN)),
            "Infinity" => Ok(Bson::Double(f64::INFINITY)),
            "new" => match self.word() {
                Some(name) => self.call(name),
                None => Err(self.error("a constructor")),
            },
            name => self.call(name),
        }
    }

    fn call(&mut self, name: &str) -> Result<Bson, Error> {
        if self.peek() != Some('(') {
            return Err(format!("Unknown value: {}", name).into());
        }
        let mut arguments: Vec<Bson> = self.arguments()?;
        if arguments.len() > 1 {
            return Err(format!("{} takes one argument", name).into());
        }
        let argument: Option<Bson> = arguments.pop();

        let value: Bson = match (name, argument) {
            ("ObjectId", None) => Bson::ObjectId(ObjectId::new()),
            ("ObjectId", Some(Bson::String(text))) => Bson::ObjectId(
                ObjectId::parse_str(&text).map_err(|_| format!("Invalid ObjectId: {}", text))?,
            ),
            ("ISODate" | "Date", None) => Bson::DateTime(DateTime::now()),
            ("ISODate" | "Date", Some(Bson::String(text))) => Bson::DateTime(values::date(&text)?),
            ("Date", Some(number)) => Bson::DateTime(DateTime::from_millis(integer(&number)?)),
            ("NumberLong" | "Long", Some(number)) => Bson::Int64(integer(&number)?),
            ("NumberInt" | "Int32", Some(number)) => Bson::Int32(
                i32::try_from(integer(&number)?).map_err(|_| "NumberInt is out of range")?,
            ),
            ("NumberDecimal" | "Decimal128", Some(number)) => {
                let text: String = match number {
                    Bson::String(text) => text,
                    number => values::shell(&number),
                };

                Bson::Decimal128(
                    Decimal128::from_str(&text)
                        .map_err(|_| format!("Invalid decimal: {}", text))?,
                )
            }
            (name, _) => return Err(format!("Unsupported value: {}(…)", name).into()),
        };

        Ok(value)
    }
}

pub fn value(text: &str) -> Result<Bson, Error> {
    let mut parser: Parser<'_> = Parser::new(text);
    let value: Bson = parser.value()?;
    parser.finish()?;

    Ok(value)
}

pub fn document(text: &str) -> Result<Document, Error> {
    match value(text)? {
        Bson::Document(document) => Ok(document),
        _ => Err("Expected a document such as { name: \"Ada\" }".into()),
    }
}

fn integer(value: &Bson) -> Result<i64, Error> {
    match value {
        Bson::Int32(number) => Ok(i64::from(*number)),
        Bson::Int64(number) => Ok(*number),
        Bson::Double(number) if number.fract() == 0.0 => Ok(*number as i64),
        Bson::String(text) => text
            .trim()
            .parse()
            .map_err(|_| format!("Invalid integer: {}", text).into()),
        value => Err(format!("Invalid integer: {}", values::shell(value)).into()),
    }
}
