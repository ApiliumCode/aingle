//! Preserve the externally tagged unit variants used by rmp-serde 0.14.
//! Apply the adapter to every nested value while streaming to the real codec.
//! A JSON intermediate would erase enum tags and binary data.

use serde::ser::{self, Serialize, Serializer};

pub(super) struct Legacy<T>(pub T);

impl<T: Serialize + ?Sized> Serialize for Legacy<&T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(Legacy(serializer))
    }
}

macro_rules! forward {
    ($($method:ident($($arg:ident: $ty:ty),*)),* $(,)?) => {$(
        fn $method(self, $($arg: $ty),*) -> Result<Self::Ok, Self::Error> {
            self.0.$method($($arg),*)
        }
    )*};
}

macro_rules! compound {
    ($($method:ident($($arg:ident: $ty:ty),*) -> $kind:ident),* $(,)?) => {$(
        type $kind = Legacy<S::$kind>;
        fn $method(self, $($arg: $ty),*) -> Result<Self::$kind, Self::Error> {
            self.0.$method($($arg),*).map(Legacy)
        }
    )*};
}

impl<S: Serializer> Serializer for Legacy<S> {
    type Ok = S::Ok;
    type Error = S::Error;

    fn is_human_readable(&self) -> bool {
        self.0.is_human_readable()
    }

    forward! {
        serialize_bool(v: bool), serialize_char(v: char), serialize_str(v: &str),
        serialize_bytes(v: &[u8]), serialize_none(), serialize_unit(),
        serialize_unit_struct(name: &'static str),
        serialize_u8(v: u8), serialize_u16(v: u16), serialize_u32(v: u32),
        serialize_u64(v: u64), serialize_u128(v: u128),
        serialize_i8(v: i8), serialize_i16(v: i16), serialize_i32(v: i32),
        serialize_i64(v: i64), serialize_i128(v: i128),
        serialize_f32(v: f32), serialize_f64(v: f64),
    }

    fn serialize_unit_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        // rmp-serde 1.x writes a string. Old guests expect { variant: nil }.
        self.0.serialize_newtype_variant(name, index, variant, &())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_some(&Legacy(value))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_newtype_struct(name, &Legacy(value))
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        self.0
            .serialize_newtype_variant(name, index, variant, &Legacy(value))
    }

    compound! {
        serialize_seq(len: Option<usize>) -> SerializeSeq,
        serialize_tuple(len: usize) -> SerializeTuple,
        serialize_tuple_struct(name: &'static str, len: usize) -> SerializeTupleStruct,
        serialize_tuple_variant(name: &'static str, index: u32, variant: &'static str, len: usize) -> SerializeTupleVariant,
        serialize_map(len: Option<usize>) -> SerializeMap,
        serialize_struct(name: &'static str, len: usize) -> SerializeStruct,
        serialize_struct_variant(name: &'static str, index: u32, variant: &'static str, len: usize) -> SerializeStructVariant,
    }
}

macro_rules! fields {
    ($kind:ident, $($method:ident($($arg:ident: $ty:ty),*)),+) => {
        impl<C: ser::$kind> ser::$kind for Legacy<C> {
            type Ok = C::Ok;
            type Error = C::Error;

            $(fn $method<T: Serialize + ?Sized>(
                &mut self, $($arg: $ty,)* value: &T,
            ) -> Result<(), Self::Error> {
                self.0.$method($($arg,)* &Legacy(value))
            })+

            fn end(self) -> Result<Self::Ok, Self::Error> {
                self.0.end()
            }
        }
    };
}

fields!(SerializeSeq, serialize_element());
fields!(SerializeTuple, serialize_element());
fields!(SerializeTupleStruct, serialize_field());
fields!(SerializeTupleVariant, serialize_field());
fields!(SerializeMap, serialize_key(), serialize_value());
fields!(SerializeStruct, serialize_field(key: &'static str));
fields!(SerializeStructVariant, serialize_field(key: &'static str));
