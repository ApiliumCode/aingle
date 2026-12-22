// Copyright (c) 2019-present Wasmer, Inc. and its affiliates.
// SPDX-License-Identifier: MIT
// Modified to use syn's native compile-error diagnostics.

use syn::{DeriveInput, parse_macro_input};

mod value_type;

#[proc_macro_derive(ValueType)]
pub fn derive_value_type(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    value_type::impl_value_type(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
