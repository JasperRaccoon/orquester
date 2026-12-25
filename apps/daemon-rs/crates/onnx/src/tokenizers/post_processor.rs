//! `create_post_processor` and the post-processors: the special tokens around the text.
use super::js::{property_of_undefined, string, text};
use super::model::Token;
use rt_core::{Error, Result};
use serde_json::Value;

pub enum PostProcessor {
    Template { single: Vec<Piece>, pair: Vec<Piece> },
    ByteLevel,
    /// `roberta` adds a second separator between the two sequences.
    Framed { cls: Token, sep: Token, roberta: bool },
    Sequence(Vec<PostProcessor>),
}

pub enum Piece {
    Special { token: Token, type_id: i64 },
    A { type_id: i64 },
    B { type_id: i64 },
}

pub struct Processed {
    pub tokens: Vec<Token>,
    pub tokens_pair: Option<Vec<Token>>,
    pub token_type_ids: Option<Vec<i64>>,
}

impl PostProcessor {
    /// `None` for a null config.
    pub fn new(config: &Value) -> Result<Option<Self>> {
        if config.is_null() {
            return Ok(None);
        }
        let framed = |roberta: bool| -> Result<Self> {
            let first = |key: &str| {
                let value = config.get(key).ok_or_else(|| property_of_undefined("0"))?;
                Ok::<Token, Error>(string(value.get(0)).into())
            };
            Ok(Self::Framed { cls: first("cls")?, sep: first("sep")?, roberta })
        };
        Ok(Some(match text(config, "type") {
            Some("TemplateProcessing") => Self::Template { single: pieces(config.get("single")), pair: pieces(config.get("pair")) },
            Some("ByteLevel") => Self::ByteLevel,
            Some("BertProcessing") => framed(false)?,
            Some("RobertaProcessing") => framed(true)?,
            Some("Sequence") => {
                let children = config.get("processors").and_then(Value::as_array).into_iter().flatten();
                Self::Sequence(children.map(Self::new).filter_map(Result::transpose).collect::<Result<_>>()?)
            }
            _ => return Err(Error::new(format!("Unknown PostProcessor type: {}", string(config.get("type"))))),
        }))
    }

    pub fn post_process(&self, tokens: Vec<Token>, tokens_pair: Option<Vec<Token>>, add_special_tokens: bool) -> Processed {
        match self {
            Self::Template { single, pair } => {
                let template = if tokens_pair.is_none() { single } else { pair };
                let second = tokens_pair.unwrap_or_default();
                let (mut out, mut types) = (Vec::with_capacity(tokens.len() + second.len() + 4), Vec::new());
                for piece in template {
                    let type_id = match piece {
                        Piece::Special { .. } if !add_special_tokens => continue,
                        Piece::Special { token, type_id } => {
                            out.push(token.clone());
                            type_id
                        }
                        Piece::A { type_id } => {
                            out.extend_from_slice(&tokens);
                            type_id
                        }
                        Piece::B { type_id } => {
                            out.extend_from_slice(&second);
                            type_id
                        }
                    };
                    types.resize(out.len(), *type_id);
                }
                Processed { tokens: out, tokens_pair: None, token_type_ids: Some(types) }
            }
            Self::ByteLevel => Processed { tokens, tokens_pair, token_type_ids: None },
            Self::Framed { cls, sep, roberta } => {
                let mut out = Vec::with_capacity(tokens.len() + 2);
                out.extend(add_special_tokens.then(|| cls.clone()));
                out.extend(tokens);
                out.extend(add_special_tokens.then(|| sep.clone()));
                let mut types = vec![0; out.len()];
                if let Some(second) = tokens_pair {
                    out.extend((add_special_tokens && *roberta).then(|| sep.clone()));
                    out.extend(second);
                    out.extend(add_special_tokens.then(|| sep.clone()));
                    types.resize(out.len(), 1);
                }
                Processed { tokens: out, tokens_pair: None, token_type_ids: Some(types) }
            }
            Self::Sequence(all) => all.iter().fold(Processed { tokens, tokens_pair, token_type_ids: None }, |p, next| next.post_process(p.tokens, p.tokens_pair, add_special_tokens)),
        }
    }
}

fn pieces(template: Option<&Value>) -> Vec<Piece> {
    let type_id = |v: &Value| v.get("type_id").and_then(Value::as_i64).unwrap_or(0);
    let read = |item: &Value| {
        if let Some(special) = item.get("SpecialToken") {
            return Some(Piece::Special { token: string(special.get("id")).into(), type_id: type_id(special) });
        }
        let sequence = item.get("Sequence")?;
        match text(sequence, "id") {
            Some("A") => Some(Piece::A { type_id: type_id(sequence) }),
            Some("B") => Some(Piece::B { type_id: type_id(sequence) }),
            _ => None,
        }
    };
    template.and_then(Value::as_array).into_iter().flatten().filter_map(read).collect()
}
