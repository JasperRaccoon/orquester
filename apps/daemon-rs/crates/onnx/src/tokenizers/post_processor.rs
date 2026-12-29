//! `create_post_processor` and the post-processors: the special tokens around the text.
use super::js::{string, text};
use super::model::Token;
use rt_core::{Error, Result};
use serde_json::Value;

pub enum PostProcessor {
    Template(Vec<Piece>),
    ByteLevel,
    Framed { cls: Token, sep: Token },
    Sequence(Vec<PostProcessor>),
}

/// A piece of the template for one text; the daemon never encodes pairs.
pub enum Piece {
    Special(Token),
    Text,
}

impl PostProcessor {
    /// `None` for a null config.
    pub fn new(config: &Value) -> Result<Option<Self>> {
        if config.is_null() {
            return Ok(None);
        }
        let first = |key: &str| {
            let value = config.get(key).ok_or_else(|| Error::undefined_read("0"))?;
            Ok::<Token, Error>(string(value.get(0)).into())
        };
        Ok(Some(match text(config, "type") {
            Some("TemplateProcessing") => Self::Template(pieces(config.get("single"))),
            Some("ByteLevel") => Self::ByteLevel,
            Some("BertProcessing" | "RobertaProcessing") => Self::Framed { cls: first("cls")?, sep: first("sep")? },
            Some("Sequence") => {
                let children = config.get("processors").and_then(Value::as_array).into_iter().flatten();
                Self::Sequence(children.map(Self::new).filter_map(Result::transpose).collect::<Result<_>>()?)
            }
            _ => return Err(Error::new(format!("Unknown PostProcessor type: {}", string(config.get("type"))))),
        }))
    }

    pub fn post_process(&self, tokens: Vec<Token>, add_special_tokens: bool) -> Vec<Token> {
        match self {
            Self::Template(pieces) => {
                let mut out = Vec::with_capacity(tokens.len() + pieces.len());
                for piece in pieces {
                    match piece {
                        Piece::Special(token) => out.extend(add_special_tokens.then(|| token.clone())),
                        Piece::Text => out.extend_from_slice(&tokens),
                    }
                }
                out
            }
            Self::Framed { cls, sep } if add_special_tokens => {
                let mut out = Vec::with_capacity(tokens.len() + 2);
                out.push(cls.clone());
                out.extend(tokens);
                out.push(sep.clone());
                out
            }
            Self::ByteLevel | Self::Framed { .. } => tokens,
            Self::Sequence(all) => all.iter().fold(tokens, |tokens, next| next.post_process(tokens, add_special_tokens)),
        }
    }
}

fn pieces(template: Option<&Value>) -> Vec<Piece> {
    let read = |item: &Value| match item.get("SpecialToken") {
        Some(special) => Some(Piece::Special(string(special.get("id")).into())),
        None => (text(item.get("Sequence")?, "id") == Some("A")).then_some(Piece::Text),
    };
    template.and_then(Value::as_array).into_iter().flatten().filter_map(read).collect()
}
