//! The pages of a column chunk (`column.js`, `datapage.js`).
use crate::assemble::{Assembled, assemble_lists};
use crate::compressors::{Compressors, snappy};
use crate::convert::{Column, convert, convert_with_dictionary};
use crate::decoded::Decoded;
use crate::encoding::{byte_stream_split, delta_binary_unpack, delta_byte_array, delta_length_byte_array, read_plain, read_rle_bit_packed_hybrid};
use crate::metadata::{ENCODINGS, PAGE_TYPES};
use crate::reader::{Reader, View, array_length, bad_length};
use crate::schema::{SchemaTree, is_flat_column, max_definition_level, max_repetition_level};
use crate::thrift::{Fields, FieldsExt, deserialize};
use crate::value::Value;
use bytes::Bytes;
use rt_core::{Error, Result};

/// A column of a row group: its values, in chunks, after `skipped` rows.
pub(crate) struct ColumnData {
    pub chunks: Vec<Decoded>,
    pub skipped: i64,
}

pub(crate) struct ColumnDecoder<'a> {
    pub column: Column<'a>,
    /// Physical type, from the column chunk.
    pub kind: Option<&'static str>,
    pub codec: Option<&'static str>,
    pub compressors: Option<Compressors>,
}
impl ColumnDecoder<'_> {
    fn path(&self) -> &[&SchemaTree] {
        self.column.schema_path
    }
}

pub(crate) fn read_column(buffer: Bytes, select_start: i64, select_end: i64, decoder: &ColumnDecoder) -> Result<ColumnData> {
    let mut reader = Reader::new(buffer);
    let flat = is_flat_column(decoder.path());
    let mut chunks: Vec<Decoded> = Vec::new();
    let mut dictionary = None;
    let (mut row_count, mut skipped) = (0i64, 0i64);
    while (!flat || row_count < select_end) && reader.offset < reader.length - 1 {
        let header = deserialize(&mut reader)?;
        let page_type = header.name(1, PAGE_TYPES);
        // Without a size, JS takes all that is left.
        let compressed = reader.view(header.int(3).unwrap_or(reader.length - reader.offset))?;
        let uncompressed_size = header.int(2);
        // The page's rows may continue the last chunk's, when that is a plain array.
        let mut previous = None;
        let page = match page_type {
            Some("DICTIONARY_PAGE") => {
                let page = header.fields(7).ok_or_else(|| Error::new("parquet dictionary page header is undefined"))?;
                let bytes = decompress_page(compressed, uncompressed_size, decoder)?;
                let values = read_plain(&mut Reader::of(&bytes), decoder.kind, page.int(1).unwrap_or(0), decoder.column.element.type_length)?;
                dictionary = Some(convert(values, &decoder.column)?);
                continue;
            }
            Some("DATA_PAGE") => {
                let page = header.fields(5).ok_or_else(|| Error::new("parquet data page header is undefined"))?;
                let num_values = page.int(1).unwrap_or(0);
                if select_start - row_count > num_values && flat {
                    Err(num_values)
                } else {
                    let bytes = decompress_page(compressed, uncompressed_size, decoder)?;
                    Ok((read_data_page(bytes, page, decoder)?, page.name(2, ENCODINGS)))
                }
            }
            Some("DATA_PAGE_V2") => {
                let page = header.fields(8).ok_or_else(|| Error::new("parquet data page header v2 is undefined"))?;
                if select_start - row_count > page.int(3).unwrap_or(0) {
                    Err(page.int(1).unwrap_or(0))
                } else {
                    Ok((read_data_page_v2(compressed, uncompressed_size, page, decoder)?, page.name(4, ENCODINGS)))
                }
            }
            other => return Err(Error::new(format!("parquet unsupported page type: {}", other.unwrap_or("undefined")))),
        };
        let (page, encoding) = match page {
            Ok(page) => page,
            Err(rows) => {
                if chunks.is_empty() {
                    skipped += rows;
                }
                row_count += rows;
                continue;
            }
        };
        let values = convert_with_dictionary(page.values, dictionary.as_ref(), encoding, &decoder.column)?;
        if matches!(chunks.last(), Some(Decoded::Values(_)))
            && let Some(Decoded::Values(last)) = chunks.pop()
        {
            previous = Some(last);
        }
        let before = previous.as_ref().map_or(0, Vec::len);
        let continued = previous.is_some();
        match assemble_lists(previous.unwrap_or_default(), &page.definition_levels, &page.repetition_levels, values, decoder.path())? {
            Assembled::Output(output) => {
                row_count += output.len() as i64 - before as i64;
                if !output.is_empty() {
                    chunks.push(Decoded::Values(output));
                }
            }
            Assembled::Values { output, values } => {
                if continued {
                    chunks.push(Decoded::Values(output));
                }
                if values.len() > 0 {
                    row_count += values.len() as i64;
                    chunks.push(values);
                }
            }
        }
    }
    Ok(ColumnData { chunks, skipped })
}

struct DataPage {
    definition_levels: Vec<i32>,
    repetition_levels: Vec<i32>,
    values: Decoded,
}

fn bit_width(value: usize) -> u32 {
    usize::BITS - value.leading_zeros()
}

fn read_data_page(bytes: View, page: &Fields, decoder: &ColumnDecoder) -> Result<DataPage> {
    let mut reader = Reader::of(&bytes);
    let path = decoder.path();
    let num_values = page.int(1).unwrap_or(0);
    let length = || array_length(num_values);
    let repetition_levels = match max_repetition_level(path) {
        0 => Vec::new(),
        max => read_rle_bit_packed_hybrid(&mut reader, bit_width(max), length()?, None)?,
    };
    let max_definition = max_definition_level(path);
    let mut definition_levels = Vec::new();
    let mut nulls = 0;
    if max_definition > 0 {
        definition_levels = read_rle_bit_packed_hybrid(&mut reader, bit_width(max_definition), length()?, None)?;
        nulls = num_values - definition_levels.iter().filter(|d| **d == max_definition as i32).count() as i64;
        if nulls == 0 {
            definition_levels.clear();
        }
    }
    let count = num_values - nulls;
    let encoding = page.name(2, ENCODINGS);
    let values = match encoding {
        Some("PLAIN_DICTIONARY" | "RLE_DICTIONARY" | "RLE") => {
            let boolean = decoder.kind == Some("BOOLEAN");
            let width = if boolean { 1 } else { reader.u8()?.into() };
            if width == 0 {
                Decoded::I32(vec![0; array_length(count).map_err(|_| bad_length(count))?])
            } else {
                let encoded = (!boolean).then_some(reader.length - reader.offset);
                let values = read_rle_bit_packed_hybrid(&mut reader, width, array_length(count)?, encoded)?;
                if boolean { booleans(&values) } else { Decoded::I32(values) }
            }
        }
        // In a version 1 page hyparquet does not read this one.
        Some("DELTA_BYTE_ARRAY") => return Err(unsupported_encoding(encoding)),
        _ => read_values(&mut reader, encoding, count, decoder)?,
    };
    Ok(DataPage { definition_levels, repetition_levels, values })
}

fn read_data_page_v2(compressed: View, uncompressed_size: Option<i64>, page: &Fields, decoder: &ColumnDecoder) -> Result<DataPage> {
    let path = decoder.path();
    let num_values = page.int(1).unwrap_or(0);
    let (definition_size, repetition_size) = (page.int(5).unwrap_or(0), page.int(6).unwrap_or(0));
    let mut reader = Reader::of(&compressed);
    let mut levels = |max: usize, size: i64| match max {
        0 => Ok(Vec::new()),
        max => read_rle_bit_packed_hybrid(&mut reader, bit_width(max), array_length(num_values)?, Some(size)),
    };
    let repetition_levels = levels(max_repetition_level(path), repetition_size)?;
    let max_definition = max_definition_level(path);
    // The definition levels start where the repetition levels' declared size ends.
    let mut at = repetition_size;
    let mut definition_levels = Vec::new();
    if max_definition > 0 {
        let mut reader = Reader::of(&compressed);
        reader.offset = at;
        definition_levels = read_rle_bit_packed_hybrid(&mut reader, bit_width(max_definition), array_length(num_values)?, Some(definition_size))?;
        at = reader.offset;
    }
    let uncompressed_size = uncompressed_size.map(|size| size - definition_size - repetition_size);
    let mut bytes = compressed.from(at);
    if page.bool(7) != Some(false) {
        bytes = decompress_page(bytes, uncompressed_size, decoder)?;
    }
    let mut reader = Reader::of(&bytes);
    let count = num_values - page.int(2).unwrap_or(0);
    let encoding = page.name(4, ENCODINGS);
    let values = match encoding {
        Some("RLE") => booleans(&read_rle_bit_packed_hybrid(&mut reader, 1, array_length(count)?, None)?),
        Some("PLAIN_DICTIONARY" | "RLE_DICTIONARY") => {
            let width = reader.u8()?.into();
            Decoded::I32(read_rle_bit_packed_hybrid(&mut reader, width, array_length(count)?, Some(uncompressed_size.unwrap_or(0) - 1))?)
        }
        Some("DELTA_BYTE_ARRAY") => delta_byte_array(&mut reader, count)?,
        _ => read_values(&mut reader, encoding, count, decoder)?,
    };
    Ok(DataPage { definition_levels, repetition_levels, values })
}

/// The encodings both page versions read alike.
fn read_values(reader: &mut Reader, encoding: Option<&str>, count: i64, decoder: &ColumnDecoder) -> Result<Decoded> {
    let type_length = decoder.column.element.type_length;
    match encoding {
        Some("PLAIN") => read_plain(reader, decoder.kind, count, type_length),
        Some("BYTE_STREAM_SPLIT") => byte_stream_split(reader, count, decoder.kind, type_length),
        Some("DELTA_BINARY_PACKED") => {
            let values = delta_binary_unpack(reader, count)?;
            Ok(if decoder.kind == Some("INT32") { Decoded::I32(values.into_iter().map(|n| n as i32).collect()) } else { Decoded::I64(values) })
        }
        Some("DELTA_LENGTH_BYTE_ARRAY") => delta_length_byte_array(reader, count),
        _ => Err(unsupported_encoding(encoding)),
    }
}
fn unsupported_encoding(encoding: Option<&str>) -> Error {
    Error::new(format!("parquet unsupported encoding: {}", encoding.unwrap_or("undefined")))
}
fn booleans(values: &[i32]) -> Decoded {
    Decoded::Values(values.iter().map(|v| Value::Bool(*v != 0)).collect())
}

fn decompress_page(compressed: View, size: Option<i64>, decoder: &ColumnDecoder) -> Result<View> {
    let codec = decoder.codec;
    let length = size.unwrap_or(0);
    let page = if codec == Some("UNCOMPRESSED") {
        compressed
    } else if let Some(decompress) = codec.and_then(|c| decoder.compressors?(c)) {
        decompress(compressed.bytes(), length)?.into()
    } else if codec == Some("SNAPPY") {
        snappy::snappy_uncompress(compressed.bytes(), length)?.into()
    } else {
        return Err(Error::new(format!("parquet unsupported compression codec: {}", codec.unwrap_or("undefined"))));
    };
    if Some(page.length as i64) != size {
        let size = size.map_or("NaN".into(), |s| s.to_string());
        return Err(Error::new(format!("parquet decompressed page length {} does not match header {size}", page.length)));
    }
    Ok(page)
}
