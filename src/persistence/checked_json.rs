//! JSON encoding for semantic data. Serde JSON normally maps non-finite
//! floats to null and uses the same representation for None and Some(null).

use serde::{Serialize, Serializer, ser};
use serde_json::{Error, Value, value::Serializer as JsonSerializer};

type Result<T> = std::result::Result<T, Error>;

pub(crate) fn encode(value: &(impl Serialize + ?Sized)) -> Result<Value> {
    value.serialize(CheckedJson)
}

struct CheckedJson;

struct Checked<'a, T: ?Sized>(&'a T);

impl<T: Serialize + ?Sized> Serialize for Checked<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        encode(self.0)
            .map_err(ser::Error::custom)?
            .serialize(serializer)
    }
}

struct Compound<C>(C);
struct Map<C> {
    inner: C,
    entries: usize,
}

macro_rules! primitive {
    ($method:ident $(, $arg:ident: $ty:ty)*) => {
        fn $method(self, $($arg: $ty),*) -> Result<Value> {
            JsonSerializer.$method($($arg),*)
        }
    };
}

macro_rules! compound {
    ($ty:ident, $method:ident, $($arg:ident: $arg_ty:ty),+) => {
        type $ty = Compound<<JsonSerializer as Serializer>::$ty>;

        fn $method(self, $($arg: $arg_ty),+) -> Result<Self::$ty> {
            JsonSerializer.$method($($arg),+).map(Compound)
        }
    };
}

impl Serializer for CheckedJson {
    type Ok = Value;
    type Error = Error;

    primitive!(serialize_bool, value: bool);
    primitive!(serialize_i8, value: i8);
    primitive!(serialize_i16, value: i16);
    primitive!(serialize_i32, value: i32);
    primitive!(serialize_i64, value: i64);
    primitive!(serialize_i128, value: i128);
    primitive!(serialize_u8, value: u8);
    primitive!(serialize_u16, value: u16);
    primitive!(serialize_u32, value: u32);
    primitive!(serialize_u64, value: u64);
    primitive!(serialize_u128, value: u128);
    primitive!(serialize_char, value: char);
    primitive!(serialize_str, value: &str);
    primitive!(serialize_bytes, value: &[u8]);
    primitive!(serialize_none);
    primitive!(serialize_unit);
    primitive!(serialize_unit_struct, name: &'static str);
    primitive!(serialize_unit_variant, name: &'static str, index: u32, variant: &'static str);

    fn serialize_f32(self, value: f32) -> Result<Value> {
        if !value.is_finite() {
            return Err(ser::Error::custom(
                "non-finite f32 needs an explicit JSON encoding",
            ));
        }
        JsonSerializer.serialize_f32(value)
    }

    fn serialize_f64(self, value: f64) -> Result<Value> {
        if !value.is_finite() {
            return Err(ser::Error::custom(
                "non-finite f64 needs an explicit JSON encoding",
            ));
        }
        JsonSerializer.serialize_f64(value)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Value> {
        let encoded = encode(value)?;
        if encoded.is_null() {
            return Err(ser::Error::custom("present option encodes as JSON null"));
        }
        Ok(encoded)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Value> {
        JsonSerializer.serialize_newtype_struct(name, &Checked(value))
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Value> {
        JsonSerializer.serialize_newtype_variant(name, index, variant, &Checked(value))
    }

    compound!(SerializeSeq, serialize_seq, len: Option<usize>);
    compound!(SerializeTuple, serialize_tuple, len: usize);
    compound!(SerializeTupleStruct, serialize_tuple_struct, name: &'static str, len: usize);
    compound!(SerializeTupleVariant, serialize_tuple_variant, name: &'static str, index: u32, variant: &'static str, len: usize);
    type SerializeMap = Map<<JsonSerializer as Serializer>::SerializeMap>;

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap> {
        Ok(Map {
            inner: JsonSerializer.serialize_map(len)?,
            entries: 0,
        })
    }
    compound!(SerializeStruct, serialize_struct, name: &'static str, len: usize);
    compound!(SerializeStructVariant, serialize_struct_variant, name: &'static str, index: u32, variant: &'static str, len: usize);
}

macro_rules! compound_elements {
    ($trait:ident, $method:ident $(, $arg:ident: $arg_ty:ty)*) => {
        impl<C: ser::$trait<Ok = Value, Error = Error>> ser::$trait for Compound<C> {
            type Ok = Value;
            type Error = Error;

            fn $method<T: Serialize + ?Sized>(&mut self, $($arg: $arg_ty,)* value: &T) -> Result<()> {
                self.0.$method($($arg,)* &Checked(value))
            }

            fn end(self) -> Result<Value> {
                self.0.end()
            }
        }
    };
}

compound_elements!(SerializeSeq, serialize_element);
compound_elements!(SerializeTuple, serialize_element);
compound_elements!(SerializeTupleStruct, serialize_field);
compound_elements!(SerializeTupleVariant, serialize_field);
compound_elements!(SerializeStruct, serialize_field, key: &'static str);
compound_elements!(SerializeStructVariant, serialize_field, key: &'static str);

impl<C: ser::SerializeMap<Ok = Value, Error = Error>> ser::SerializeMap for Map<C> {
    type Ok = Value;
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<()> {
        self.inner.serialize_key(key)
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<()> {
        self.inner.serialize_value(&Checked(value))?;
        self.entries += 1;
        Ok(())
    }

    fn end(self) -> Result<Value> {
        let value = self.inner.end()?;
        if value
            .as_object()
            .is_some_and(|fields| fields.len() != self.entries)
        {
            return Err(ser::Error::custom(
                "distinct map entries use the same JSON key",
            ));
        }
        Ok(value)
    }
}
