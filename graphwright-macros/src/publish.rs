use super::{graphwright_path, identity, internal, readable};
use proc_macro2::TokenStream;
use quote::quote;
use std::collections::BTreeSet;
use syn::{
    Attribute, Data, DeriveInput, Error, Fields, Ident, LitStr, Meta, Result, Type, parse_quote,
};

fn options(attrs: &[Attribute], name: &Ident) -> Result<Option<(LitStr, LitStr)>> {
    let mut found = false;
    let mut key = None;
    let mut label = None;
    for attr in attrs.iter().filter(|a| a.path().is_ident("publish")) {
        if found {
            return Err(Error::new_spanned(attr, "duplicate publish attribute"));
        }
        found = true;
        if !matches!(attr.meta, Meta::Path(_)) {
            attr.parse_nested_meta(|meta| {
                let target = if meta.path.is_ident("key") && key.is_none() {
                    &mut key
                } else if meta.path.is_ident("label") && label.is_none() {
                    &mut label
                } else {
                    return Err(meta.error(
                        "expected key or label. The field type determines the published shape",
                    ));
                };
                *target = Some(identity(meta.value()?.parse()?)?);
                Ok(())
            })?;
        }
    }
    Ok(found.then(|| {
        (
            key.unwrap_or_else(|| readable(name)),
            label.unwrap_or_else(|| readable(name)),
        )
    }))
}

fn unique(keys: &mut BTreeSet<String>, key: &LitStr) -> Result<()> {
    if !keys.insert(key.value()) {
        return Err(Error::new(key.span(), "duplicate published key"));
    }
    Ok(())
}

struct Body {
    pattern: TokenStream,
    shape: TokenStream,
    value: TokenStream,
}

fn body(fields: &Fields, types: &mut Vec<Type>) -> Result<Body> {
    let gw = graphwright_path();
    let mut keys = BTreeSet::new();
    let mut shapes = Vec::new();
    let mut values = Vec::new();
    let mut bindings = Vec::new();
    let pattern = match fields {
        Fields::Unnamed(fields) => {
            if fields.unnamed.len() != 1 {
                return Err(Error::new_spanned(
                    fields,
                    "use named fields or a single transparent payload",
                ));
            }
            let field = &fields.unnamed[0];
            reject_attributes(&field.attrs)?;
            let ty = &field.ty;
            types.push(ty.clone());
            let data = internal("__gw_payload");
            return Ok(Body {
                pattern: quote!((#data)),
                shape: quote!(<#ty as #gw::Publish>::shape()),
                value: quote!(#gw::Publish::publish(#data)?),
            });
        }
        Fields::Unit => quote!(),
        Fields::Named(fields) => {
            for field in &fields.named {
                let name = field.ident.as_ref().unwrap();
                let Some((key, label)) = options(&field.attrs, name)? else {
                    continue;
                };
                unique(&mut keys, &key)?;
                let ty = &field.ty;
                types.push(ty.clone());
                let binding = internal(&format!("__gw_field_{}", bindings.len()));
                bindings.push(quote!(#name: #binding));
                shapes.push(quote!(#gw::PublishedField {
                    key: #key.into(), label: #label.into(), shape: <#ty as #gw::Publish>::shape(),
                }));
                values.push(quote!((#key.into(), #gw::Publish::publish(#binding)?)));
            }
            quote!({ #(#bindings,)* .. })
        }
    };
    Ok(Body {
        pattern,
        shape: quote!(#gw::PublishedShape::Record(::std::vec![#(#shapes),*])),
        value: quote!(#gw::PublishedValue::Record(::std::vec![#(#values),*])),
    })
}

fn reject_attributes(attrs: &[Attribute]) -> Result<()> {
    if let Some(attr) = attrs.iter().find(|a| a.path().is_ident("publish")) {
        return Err(Error::new_spanned(
            attr,
            "mark named fields or enum variants with #[publish]",
        ));
    }
    Ok(())
}

pub fn derive(mut input: DeriveInput) -> Result<TokenStream> {
    let gw = graphwright_path();
    let name = &input.ident;
    reject_attributes(&input.attrs)?;
    let mut types = Vec::new();
    let (shape, value) = match &input.data {
        Data::Struct(data) => {
            let Body {
                pattern,
                shape,
                value,
            } = body(&data.fields, &mut types)?;
            if types.is_empty() {
                return Err(Error::new(
                    name.span(),
                    "mark at least one field with #[publish]",
                ));
            }
            (shape, quote!({let Self #pattern = self; #value}))
        }
        Data::Enum(data) => {
            let mut shapes = Vec::new();
            let mut arms = Vec::new();
            let mut keys = BTreeSet::new();
            for variant in &data.variants {
                let ident = &variant.ident;
                let (key, label) = options(&variant.attrs, ident)?
                    .unwrap_or_else(|| (readable(ident), readable(ident)));
                unique(&mut keys, &key)?;
                let Body {
                    pattern,
                    shape,
                    value,
                } = body(&variant.fields, &mut types)?;
                shapes.push(quote!(#gw::PublishedField {
                    key: #key.into(), label: #label.into(), shape: #shape,
                }));
                arms.push(
                    quote!(Self::#ident #pattern => #gw::PublishedValue::Variant(
                        #key.into(), ::std::boxed::Box::new(#value)
                    )),
                );
            }
            (
                quote!(#gw::PublishedShape::Union(::std::vec![#(#shapes),*])),
                quote!(match self { #(#arms,)* }),
            )
        }
        Data::Union(_) => return Err(Error::new(name.span(), "use an enum for a published union")),
    };
    for ty in types {
        input
            .generics
            .make_where_clause()
            .predicates
            .push(parse_quote!(#ty: #gw::Publish));
    }
    let (generics, args, bounds) = input.generics.split_for_impl();
    Ok(quote! {
        impl #generics #gw::Publish for #name #args #bounds {
            fn shape() -> #gw::PublishedShape { #shape }
            fn publish(&self) -> #gw::Result<#gw::PublishedValue> {
                ::core::result::Result::Ok(#value)
            }
        }
    })
}

pub fn key(mut input: DeriveInput) -> Result<TokenStream> {
    let gw = graphwright_path();
    let name = &input.ident;
    let Data::Struct(data) = &input.data else {
        return Err(Error::new(
            name.span(),
            "derive PublishKey on a single-field key type",
        ));
    };
    if data.fields.len() != 1 {
        return Err(Error::new(
            name.span(),
            "derive PublishKey on a single-field key type",
        ));
    }
    let field = data.fields.iter().next().unwrap();
    let ty = &field.ty;
    let member = field
        .ident
        .as_ref()
        .map_or_else(|| quote!(0), |name| quote!(#name));
    input
        .generics
        .make_where_clause()
        .predicates
        .push(parse_quote!(#ty: #gw::PublishKey));
    let (generics, args, bounds) = input.generics.split_for_impl();
    Ok(quote! {
        impl #generics #gw::PublishKey for #name #args #bounds {
            fn publish_key(&self) -> ::std::string::String {
                #gw::PublishKey::publish_key(&self.#member)
            }
        }
    })
}
