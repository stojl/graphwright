use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{format_ident, quote, quote_spanned};
use std::collections::{BTreeMap, BTreeSet};
use syn::{
    Attribute, Error, Expr, Ident, LitStr, Member, Pat, Path, Result, Token, Type, Visibility,
    braced, bracketed, parenthesized,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
    visit::{self, Visit},
};

mod publish;

#[proc_macro_derive(Publish, attributes(publish))]
pub fn derive_publish(input: TokenStream) -> TokenStream {
    publish::derive(syn::parse_macro_input!(input as syn::DeriveInput))
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[proc_macro_derive(PublishKey)]
pub fn derive_publish_key(input: TokenStream) -> TokenStream {
    publish::key(syn::parse_macro_input!(input as syn::DeriveInput))
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

mod keyword {
    syn::custom_keyword!(publish);
    syn::custom_keyword!(config);
    syn::custom_keyword!(param);
    syn::custom_keyword!(node);
    syn::custom_keyword!(module);
    syn::custom_keyword!(alias);
}

struct Definition {
    definition: Option<LitStr>,
    config_schema: Option<LitStr>,
    model_schema_version: Option<u32>,
    module_schema_version: Option<u32>,
    visibility: Visibility,
    name: Ident,
    key: Option<LitStr>,
    params: Vec<Parameter>,
    body: Body,
}

struct Body {
    items: Vec<Item>,
    published: Vec<Reference>,
}

struct Parameter {
    config: bool,
    name: Ident,
    ty: Type,
}

impl Parse for Parameter {
    fn parse(input: ParseStream) -> Result<Self> {
        Ok(Self {
            config: input.parse::<Option<keyword::config>>()?.is_some(),
            name: input.parse()?,
            ty: {
                input.parse::<Token![:]>()?;
                input.parse()?
            },
        })
    }
}

impl Parse for Definition {
    fn parse(input: ParseStream) -> Result<Self> {
        let (options, _) = parse_attributes(input)?;
        let mut definition = None;
        let mut config_schema = None;
        let mut model_schema_version = None;
        let mut module_schema_version = None;
        for (option, value) in options {
            match option.to_string().as_str() {
                "definition" if definition.is_none() => definition = Some(identity(value)?),
                "config_schema" if config_schema.is_none() => {
                    config_schema = Some(identity(value)?)
                }
                "model_schema_version" if model_schema_version.is_none() => {
                    model_schema_version = Some(schema_version(value)?);
                }
                "module_schema_version" if module_schema_version.is_none() => {
                    module_schema_version = Some(schema_version(value)?);
                }
                _ => {
                    return Err(Error::new(
                        option.span(),
                        "unknown or duplicate root graph option",
                    ));
                }
            }
        }
        let visibility = input.parse()?;
        let name = input.parse()?;
        let key = stable_key(input)?;
        let params;
        parenthesized!(params in input);
        let body = parse_body(input)?;
        Ok(Self {
            definition,
            config_schema,
            model_schema_version,
            module_schema_version,
            visibility,
            name,
            key,
            params: params
                .parse_terminated(Parameter::parse, Token![,])?
                .into_iter()
                .collect(),
            body,
        })
    }
}

struct Item {
    visibility: Visibility,
    name: Ident,
    key: Option<LitStr>,
    options: GraphOptions,
    docs: Option<LitStr>,
    kind: Kind,
}

enum Kind {
    Param {
        ty: Type,
        default: Option<Expr>,
    },
    Constant {
        ty: Type,
        value: Expr,
    },
    Alias {
        ty: Type,
        target: Reference,
    },
    Node {
        ty: Type,
        fallible: bool,
        function: Path,
        args: Vec<Reference>,
    },
    Conditional {
        ty: Type,
        selector: Reference,
        arms: Vec<(Pat, Reference)>,
    },
    Inline(Body),
    Instance(Instance),
    Collection {
        pattern: Box<Pat>,
        values: Box<Expr>,
        key: Box<Expr>,
        instance: Instance,
    },
}

struct Instance {
    ty: Path,
    args: Vec<Expr>,
}

impl Parse for Instance {
    fn parse(input: ParseStream) -> Result<Self> {
        let ty = input.call(Path::parse_mod_style)?;
        let args;
        parenthesized!(args in input);
        Ok(Self {
            ty,
            args: args
                .parse_terminated(Expr::parse, Token![,])?
                .into_iter()
                .collect(),
        })
    }
}

struct Reference {
    base: Ident,
    fields: Vec<Ident>,
    member: Option<(Selection, Vec<Ident>)>,
    keyed: bool,
}

enum Selection {
    Wildcard,
    Key(Box<Expr>),
}

impl Parse for Reference {
    fn parse(input: ParseStream) -> Result<Self> {
        let base: Ident = input.parse()?;
        if base == "keyed" && input.peek(syn::token::Paren) {
            let body;
            parenthesized!(body in input);
            let mut reference: Self = body.parse()?;
            if !body.is_empty()
                || !matches!(reference.member, Some((Selection::Wildcard, _)))
                || reference.keyed
            {
                return Err(Error::new(
                    base.span(),
                    "keyed takes one wildcard projection",
                ));
            }
            reference.keyed = true;
            return Ok(reference);
        }
        let fields = parse_fields(input)?;
        let member = if input.peek(syn::token::Bracket) {
            let index;
            bracketed!(index in input);
            let lookahead = index.fork();
            let selection =
                if lookahead.parse::<Option<Token![*]>>()?.is_some() && lookahead.is_empty() {
                    index.parse::<Token![*]>()?;
                    Selection::Wildcard
                } else {
                    Selection::Key(Box::new(index.parse()?))
                };
            if !index.is_empty() {
                return Err(index.error("expected one collection key"));
            }
            let members = parse_fields(input)?;
            if members.is_empty() {
                return Err(input.error("a collection reference must select a public member"));
            }
            Some((selection, members))
        } else {
            None
        };
        Ok(Self {
            base,
            fields,
            member,
            keyed: false,
        })
    }
}

fn parse_fields(input: ParseStream) -> Result<Vec<Ident>> {
    let mut fields = Vec::new();
    while input.peek(Token![.]) {
        input.parse::<Token![.]>()?;
        fields.push(input.parse()?);
    }
    Ok(fields)
}

fn parse_body(input: ParseStream) -> Result<Body> {
    let body;
    braced!(body in input);
    let mut items = Vec::new();
    let mut published = Vec::new();
    while !body.is_empty() {
        if body.parse::<Option<keyword::publish>>()?.is_some() {
            let entries;
            braced!(entries in body);
            published.extend(entries.parse_terminated(Reference::parse, Token![,])?);
            body.parse::<Option<Token![;]>>()?;
        } else {
            items.push(body.parse()?);
        }
    }
    Ok(Body { items, published })
}

fn stable_key(input: ParseStream) -> Result<Option<LitStr>> {
    if input.parse::<Option<Token![@]>>()?.is_some() {
        Ok(Some(input.parse()?))
    } else {
        Ok(None)
    }
}

type GraphOptions = Vec<(Ident, Expr)>;

/// A literal forwarded by an outer `macro_rules!` arrives in an invisible group.
fn ungroup(mut value: Expr) -> Expr {
    while let Expr::Group(group) = value {
        value = *group.expr;
    }
    value
}

fn identity(value: Expr) -> Result<LitStr> {
    match ungroup(value) {
        Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(identity),
            ..
        }) if !identity.value().trim().is_empty() => Ok(identity),
        value => Err(Error::new_spanned(
            value,
            "expected a nonempty string identity",
        )),
    }
}

fn schema_version(value: Expr) -> Result<u32> {
    let value = ungroup(value);
    if let Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Int(version),
        ..
    }) = &value
    {
        let version = version.base10_parse()?;
        if version > 0 {
            return Ok(version);
        }
    }
    Err(Error::new_spanned(
        value,
        "expected a positive schema version",
    ))
}

fn parse_attributes(input: ParseStream) -> Result<(GraphOptions, Option<LitStr>)> {
    let mut options = Vec::new();
    let mut docs = Vec::new();
    for attribute in input.call(Attribute::parse_outer)? {
        if let syn::Meta::NameValue(doc) = &attribute.meta
            && doc.path.is_ident("doc")
            && let Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(text),
                ..
            }) = &doc.value
        {
            let text = text.value();
            docs.push(text.strip_prefix(' ').unwrap_or(&text).to_owned());
            continue;
        }
        if !attribute.path().is_ident("graph") {
            return Err(Error::new_spanned(attribute, "unknown model attribute"));
        }
        for option in attribute
            .parse_args_with(Punctuated::<syn::MetaNameValue, Token![,]>::parse_terminated)?
        {
            let name = option
                .path
                .get_ident()
                .ok_or_else(|| Error::new_spanned(&option.path, "expected an option name"))?;
            options.push((name.clone(), option.value));
        }
    }
    let docs = (!docs.is_empty()).then(|| LitStr::new(docs.join("\n").trim(), Span::call_site()));
    Ok((options, docs))
}

impl Parse for Item {
    fn parse(input: ParseStream) -> Result<Self> {
        let (options, docs) = parse_attributes(input)?;
        let visibility = input.parse()?;
        if input.peek(keyword::module) {
            input.parse::<keyword::module>()?;
            let name = input.parse()?;
            let key = stable_key(input)?;
            let kind = if input.peek(syn::token::Brace) {
                Kind::Inline(parse_body(input)?)
            } else {
                input.parse::<Token![=]>()?;
                let kind = if input.parse::<Option<Token![for]>>()?.is_some() {
                    let pattern = input.call(Pat::parse_single)?;
                    input.parse::<Token![in]>()?;
                    let values = input.call(Expr::parse_without_eager_brace)?;
                    let body;
                    braced!(body in input);
                    let member_key = body.parse()?;
                    body.parse::<Token![=>]>()?;
                    let instance = body.parse()?;
                    if !body.is_empty() {
                        return Err(body.error("expected one module instance"));
                    }
                    Kind::Collection {
                        pattern: Box::new(pattern),
                        values: Box::new(values),
                        key: Box::new(member_key),
                        instance,
                    }
                } else {
                    Kind::Instance(input.parse()?)
                };
                input.parse::<Token![;]>()?;
                kind
            };
            return Ok(Self {
                visibility,
                name,
                key,
                options,
                docs,
                kind,
            });
        }
        let fallible = input.parse::<Option<Token![try]>>()?.is_some();
        let kind_param = !fallible && input.parse::<Option<keyword::param>>()?.is_some();
        let constant =
            !fallible && !kind_param && input.parse::<Option<Token![const]>>()?.is_some();
        let alias = !fallible
            && !kind_param
            && !constant
            && input.parse::<Option<keyword::alias>>()?.is_some();
        if !(kind_param || constant || alias) {
            input.parse::<keyword::node>()?;
        }
        let name: Ident = input.parse()?;
        let key = stable_key(input)?;
        input
            .parse::<Token![:]>()
            .map_err(|_| Error::new(name.span(), "an explicit value type is required"))?;
        let ty = input.parse()?;
        let kind = if kind_param {
            let default = if input.parse::<Option<Token![=]>>()?.is_some() {
                Some(input.parse()?)
            } else {
                None
            };
            Kind::Param { ty, default }
        } else if constant {
            input.parse::<Token![=]>()?;
            Kind::Constant {
                ty,
                value: input.parse()?,
            }
        } else if alias {
            input.parse::<Token![=]>()?;
            Kind::Alias {
                ty,
                target: input.parse()?,
            }
        } else {
            input.parse::<Token![=]>()?;
            if input.parse::<Option<Token![match]>>()?.is_some() {
                if fallible {
                    return Err(Error::new(
                        name.span(),
                        "conditional nodes take their failures from selected dependencies",
                    ));
                }
                let selector = input.parse()?;
                let arms;
                braced!(arms in input);
                let arms = arms
                    .parse_terminated(
                        |arm| {
                            let pattern = arm.call(Pat::parse_multi_with_leading_vert)?;
                            arm.parse::<Token![=>]>()?;
                            Ok((pattern, arm.parse()?))
                        },
                        Token![,],
                    )?
                    .into_iter()
                    .collect();
                input.parse::<Token![;]>()?;
                return Ok(Self {
                    visibility,
                    name,
                    key,
                    options,
                    docs,
                    kind: Kind::Conditional { ty, selector, arms },
                });
            }
            let function = input.call(Path::parse_mod_style)?;
            let args;
            parenthesized!(args in input);
            let args = args
                .parse_terminated(Reference::parse, Token![,])?
                .into_iter()
                .collect();
            Kind::Node {
                ty,
                fallible,
                function,
                args,
            }
        };
        input.parse::<Token![;]>()?;
        Ok(Self {
            visibility,
            name,
            key,
            options,
            docs,
            kind,
        })
    }
}

#[proc_macro]
pub fn module(input: TokenStream) -> TokenStream {
    let definition = syn::parse_macro_input!(input as Definition);
    expand(definition)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

/// Opt in to immutable Graphwright values. `#[graph(schema = "…")]` gives a
/// Serde type a stable persisted identity in every graph that declares it.
#[proc_macro_derive(Value, attributes(graph))]
pub fn derive_value(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    expand_value(input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn expand_value(input: syn::DeriveInput) -> Result<Tokens> {
    let mut schema = None;
    for attribute in input
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("graph"))
    {
        attribute.parse_nested_meta(|meta| {
            if !meta.path.is_ident("schema") || schema.is_some() {
                return Err(meta.error("expected a single schema identity"));
            }
            schema = Some(identity(meta.value()?.parse()?)?);
            Ok(())
        })?;
    }
    let generic = input.generics.type_params().next().is_some()
        || input.generics.const_params().next().is_some();
    if let Some(schema) = schema.as_ref().filter(|_| generic) {
        return Err(Error::new_spanned(
            schema,
            "each instance of a generic type needs its own schema. Implement Value::codec",
        ));
    }
    let name = input.ident;
    let (generics, args, bounds) = input.generics.split_for_impl();
    let gw = graphwright_path();
    let codec = schema.map(|schema| {
        quote! {
            fn codec() -> ::core::option::Option<#gw::Codec<Self>> {
                ::core::option::Option::Some(#gw::Codec::serde(#schema))
            }
        }
    });
    Ok(quote! {
        impl #generics #gw::Value for #name #args #bounds { #codec }
    })
}

fn graphwright_path() -> Tokens {
    match proc_macro_crate::crate_name("graphwright") {
        Ok(proc_macro_crate::FoundCrate::Name(name)) => {
            let name = Ident::new(&name, Span::call_site());
            quote!(::#name)
        }
        _ => quote!(::graphwright),
    }
}

fn readable(name: &Ident) -> LitStr {
    LitStr::new(name.to_string().trim_start_matches("r#"), name.span())
}

fn internal(name: &str) -> Ident {
    Ident::new(name, Span::mixed_site())
}

fn private_field(base: &str, items: &[Item]) -> Ident {
    let mut name = base.to_owned();
    while items
        .iter()
        .any(|item| readable(&item.name).value() == name)
    {
        name.push('_');
    }
    internal(&name)
}

#[derive(Default)]
struct Phases {
    structs: Vec<Tokens>,
    declare: Vec<Tokens>,
    wire: Vec<Tokens>,
    finish: Vec<Tokens>,
    next_slot: usize,
}

impl Phases {
    fn slot(&mut self) -> Ident {
        self.next_slot += 1;
        Ident::new(&format!("__gw_{}", self.next_slot), Span::mixed_site())
    }
}

#[derive(Clone)]
struct MemberName {
    slot: Ident,
    inline: Option<Names>,
    exposed: bool,
    value: bool,
}

type Names = BTreeMap<String, MemberName>;

struct Generator {
    gw: Tokens,
    visibility: Visibility,
    builder: Ident,
    phases: Phases,
}

fn expand(definition: Definition) -> Result<Tokens> {
    let Definition {
        definition,
        config_schema,
        model_schema_version,
        module_schema_version,
        visibility,
        name,
        key,
        params,
        body: Body { items, published },
    } = definition;
    let gw = graphwright_path();
    let builder = internal("__gw_builder");
    let scope = internal("__gw_scope");
    let published_field = private_field("__gw_published", &items);
    let interface = internal("__gw_interface");
    let incoming_args = internal("__gw_bindings");
    let defaults = internal("__gw_defaults");
    let module_id = private_field("__gw_id", &items);
    let incoming = private_field("__gw_incoming", &items);
    let root_key = key.unwrap_or_else(|| readable(&name));
    let definition = definition.map_or_else(
        || quote!(::core::concat!(::core::module_path!(), "::", #root_key)),
        |identity| quote!(#identity),
    );
    let name_string = readable(&name);
    let module_schema_version =
        module_schema_version.map(|version| quote!(const SCHEMA_VERSION: u32 = #version;));
    let mut generator = Generator {
        gw: gw.clone(),
        visibility: visibility.clone(),
        builder: builder.clone(),
        phases: Phases::default(),
    };

    let mut seen = BTreeSet::new();
    let mut incoming_names = Names::new();
    let mut build_params = Vec::new();
    let mut config_types = Vec::new();
    let mut binding_types = Vec::new();
    let mut config_values = Vec::new();
    let mut binding_values = Vec::new();
    let mut config_pattern = Vec::new();
    let mut binding_pattern = Vec::new();
    let mut incoming_slots = Vec::new();
    let mut incoming_types = Vec::new();
    let mut bind_statements = Vec::new();

    for param in &params {
        let Parameter { config, name, ty } = param;
        if !seen.insert(readable(name).value()) {
            return Err(Error::new(name.span(), "duplicate module parameter"));
        }
        if *config {
            build_params.push(quote!(#name: #ty));
            config_types.push(quote!(#ty));
            binding_types.push(quote!(()));
            config_values.push(quote!(#name));
            binding_values.push(quote!(()));
            config_pattern.push(quote!(#name));
            binding_pattern.push(quote!(()));
        } else {
            let slot = generator.phases.slot();
            let index = syn::Index::from(incoming_slots.len());
            let text = readable(name);
            let source =
                quote_spanned!(name.span()=> ::core::file!(), ::core::line!(), ::core::column!());
            let passed = generator.phases.slot();
            incoming_names.insert(
                text.value(),
                MemberName {
                    slot: slot.clone(),
                    inline: None,
                    exposed: false,
                    value: true,
                },
            );
            incoming_slots.push(slot.clone());
            incoming_types.push(quote!(#gw::Node<#ty>));
            build_params.push(quote!(#name: impl ::core::convert::Into<#gw::Node<#ty>>));
            config_types.push(quote!(()));
            binding_types.push(quote!(#gw::Node<#ty>));
            config_values.push(quote!(()));
            binding_values.push(quote!(#name.into()));
            config_pattern.push(quote!(()));
            binding_pattern.push(quote!(#passed));
            generator.phases.declare.push(quote! {
                let #slot = #builder.incoming::<#ty>(&#scope, #text)?;
                #builder.__source_location(#slot, #source)?;
            });
            bind_statements.push(quote!(#builder.bind(#interface.#incoming.#index, #passed)?;));
        }
    }

    for item in &items {
        if incoming_names.contains_key(&readable(&item.name).value()) {
            return Err(Error::new(
                item.name.span(),
                "member duplicates an incoming dependency",
            ));
        }
    }
    let locals = generator.names(&items)?;
    let (fields, field_values) =
        generator.scope(&name, &scope, &incoming_names, &locals, &items, &published)?;
    let Phases {
        structs,
        declare,
        wire,
        finish,
        ..
    } = generator.phases;
    let root_definition = if incoming_slots.is_empty() {
        let config_schema =
            config_schema.map(|schema| quote!(const CONFIG_SCHEMA: &'static str = #schema;));
        let schema_version =
            model_schema_version.map(|version| quote!(const SCHEMA_VERSION: u32 = #version;));
        let (ty, pattern, args) = match params.as_slice() {
            [] => (quote!(()), quote!(()), quote!()),
            [parameter] => {
                let ty = &parameter.ty;
                let name = &parameter.name;
                (quote!(#ty), quote!(#name), quote!(#name))
            }
            _ => (
                quote!((#(#config_types,)*)),
                quote!((#(#config_pattern,)*)),
                quote!(#(#config_pattern),*),
            ),
        };
        quote! {
            impl #gw::ModelDefinition for #name {
                type Config = #ty;
                #config_schema
                #schema_version

                fn build(#builder: &mut #gw::GraphBuilder, #pattern: Self::Config) -> #gw::Result<Self> {
                    Self::build(#builder, #args)
                }
            }
        }
    } else {
        if config_schema.is_some() || model_schema_version.is_some() {
            return Err(Error::new(
                name.span(),
                "model schemas require a root without incoming ports",
            ));
        }
        quote!()
    };
    Ok(quote! {
        #(#structs)*
        #visibility struct #name {
            #module_id: #gw::ModuleId,
            #incoming: (#(#incoming_types,)*),
            #(#fields,)*
        }
        #root_definition

        impl #name {
            pub fn module_id(&self) -> &#gw::ModuleId { &self.#module_id }
            /// Targets published locally by this module, in declaration order.
            pub fn published(&self) -> #gw::Targets { self.#published_field.clone() }

            pub fn build(#builder: &mut #gw::GraphBuilder, #(#build_params),*) -> #gw::Result<Self> {
                #builder.__default_build_version(::core::concat!(::core::env!("CARGO_PKG_NAME"), "@", ::core::env!("CARGO_PKG_VERSION")));
                if let ::core::option::Option::Some(identity) = ::core::option_env!("GRAPHWRIGHT_BUILD_IDENTITY") {
                    #builder.build_identity(identity)?;
                }
                let #scope = #builder.root(#root_key, #name_string, <Self as #gw::ModuleDefinition>::DEFINITION)?;
                let #interface = <Self as #gw::ModuleDefinition>::declare(#builder, #scope, (#(#config_values,)*))?;
                <Self as #gw::ModuleDefinition>::bind(#builder, &#interface, (#(#binding_values,)*))?;
                ::core::result::Result::Ok(#interface)
            }
        }

        impl #gw::ModuleDefinition for #name {
            type Construction = (#(#config_types,)*);
            type Bindings = (#(#binding_types,)*);
            const DEFINITION: &'static str = #definition;
            #module_schema_version

            #[allow(unused_variables)]
            fn declare(
                #builder: &mut #gw::GraphBuilder,
                #scope: #gw::graph::Module,
                #defaults: Self::Construction,
            ) -> #gw::Result<Self> {
                #builder.__check_template(&#scope)?;
                #builder.module_schema_version(&#scope, <Self as #gw::ModuleDefinition>::SCHEMA_VERSION)?;
                let (#(#config_pattern,)*) = #defaults;
                #(#declare)*
                #(#wire)*
                #(#finish)*
                ::core::result::Result::Ok(Self {
                    #module_id: #scope.module_id().clone(),
                    #incoming: (#(#incoming_slots,)*),
                    #(#field_values,)*
                })
            }

            fn bind(
                #builder: &mut #gw::GraphBuilder,
                #interface: &Self,
                #incoming_args: Self::Bindings,
            ) -> #gw::Result<()> {
                let (#(#binding_pattern,)*) = #incoming_args;
                #(#bind_statements)*
                ::core::result::Result::Ok(())
            }
        }
    })
}

impl Generator {
    fn names(&mut self, items: &[Item]) -> Result<Names> {
        let mut locals = Names::new();
        for item in items {
            let text = readable(&item.name).value();
            if locals.contains_key(&text) {
                return Err(Error::new(item.name.span(), "duplicate module member"));
            }
            let inline = match &item.kind {
                Kind::Inline(body) => Some(self.names(&body.items)?),
                _ => None,
            };
            locals.insert(
                text,
                MemberName {
                    slot: self.phases.slot(),
                    inline,
                    exposed: !matches!(item.visibility, Visibility::Inherited),
                    value: matches!(
                        item.kind,
                        Kind::Param { .. }
                            | Kind::Node { .. }
                            | Kind::Conditional { .. }
                            | Kind::Constant { .. }
                            | Kind::Alias { .. }
                    ),
                },
            );
        }
        Ok(locals)
    }

    fn scope(
        &mut self,
        owner_type: &Ident,
        scope: &Ident,
        outer: &Names,
        locals: &Names,
        items: &[Item],
        published: &[Reference],
    ) -> Result<(Vec<Tokens>, Vec<Tokens>)> {
        let mut names = outer.clone();
        names.extend(locals.clone());
        let mut fields = Vec::new();
        let mut values = Vec::new();
        for item in items {
            let name = &item.name;
            let public = !matches!(item.visibility, Visibility::Inherited);
            let ty = self.item(owner_type, scope, &names, item)?;
            if public {
                let visibility = &item.visibility;
                let slot = &names[&readable(name).value()].slot;
                fields.push(quote!(#visibility #name: #ty));
                values.push(quote!(#name: #slot));
            }
        }
        let gw = &self.gw;
        let builder = &self.builder;
        let field = private_field("__gw_published", items);
        fields.push(quote!(#field: #gw::Targets));
        if published.is_empty() {
            values.push(quote!(#field: #gw::Targets::new()));
        } else {
            for reference in published {
                if reference.keyed {
                    return Err(Error::new(
                        reference.base.span(),
                        "published wildcards already retain member keys",
                    ));
                }
                let value = reference.render(&names, gw, &mut self.phases)?;
                let call = match &reference.member {
                    Some((Selection::Wildcard, _)) => {
                        quote!(#builder.publish_projection(&#scope, #value)?;)
                    }
                    _ => quote!(#builder.publish(&#scope, #value)?;),
                };
                self.phases.wire.push(call);
            }
            values.push(quote!(#field: #builder.published_targets(&#scope)?));
        }
        Ok((fields, values))
    }

    fn item(
        &mut self,
        owner_type: &Ident,
        scope: &Ident,
        names: &Names,
        item: &Item,
    ) -> Result<Tokens> {
        let gw = self.gw.clone();
        let builder = self.builder.clone();
        let name = readable(&item.name);
        let source =
            quote_spanned!(item.name.span()=> ::core::file!(), ::core::line!(), ::core::column!());
        let key = item.key.as_ref().unwrap_or(&name);
        let member_name = &names[&name.value()];
        let slot = &member_name.slot;
        match &item.kind {
            Kind::Param { ty, default } => {
                let default = default.as_ref().map_or_else(
                    || quote!(::core::option::Option::None),
                    |expr| quote!(::core::option::Option::Some(#expr)),
                );
                let options = options(item, &gw, quote!("param@1"), true)?;
                self.phases.declare.push(quote! {
                    let #slot = #builder.param::<#ty>(&#scope, #key, #name, #default, #options)?;
                    #builder.__source_location(#slot, #source)?;
                });
                Ok(quote!(#gw::Param<#ty>))
            }
            Kind::Constant { ty, value } => {
                let options = options(item, &gw, quote!("constant@1"), false)?;
                let annotations = annotations(item, &builder, slot, false)?;
                self.phases.declare.push(quote! {
                    let #slot = #builder.constant::<#ty>(&#scope, #key, #name, #value, #options)?;
                    #builder.__source_location(#slot, #source)?;
                    #annotations
                });
                Ok(quote!(#gw::Node<#ty>))
            }
            Kind::Alias { ty, target } => {
                check_no_options(item)?;
                let public = !matches!(item.visibility, Visibility::Inherited);
                let target = target.render(names, &gw, &mut self.phases)?;
                self.phases.declare.push(quote! {
                    let #slot = #builder.alias::<#ty>(&#scope, #key, #name, #public)?;
                    #builder.__source_location(#slot, #source)?;
                });
                self.phases
                    .wire
                    .push(quote!(#builder.bind(#slot, #target)?;));
                Ok(quote!(#gw::Node<#ty>))
            }
            Kind::Node {
                ty,
                fallible,
                function,
                args,
            } => {
                let args = args
                    .iter()
                    .map(|reference| reference.render(names, &gw, &mut self.phases))
                    .collect::<Result<Vec<_>>>()?;
                let implementation = quote!(::core::concat!(
                    ::core::module_path!(),
                    "::",
                    ::core::stringify!(#function),
                    "@",
                    ::core::env!("CARGO_PKG_VERSION")
                ));
                let options = options(item, &gw, implementation, false)?;
                let annotations = annotations(item, &builder, slot, false)?;
                let cutoff = cutoff(item, &builder, slot)?;
                self.phases.declare.push(quote! {
                    let #slot = #builder.reserve::<#ty>(&#scope, #key, #name, #options)?;
                    #builder.__source_location(#slot, #source)?;
                    #annotations
                    #cutoff
                });
                let define = if *fallible {
                    quote!(try_define)
                } else {
                    quote!(define)
                };
                let resource = item.options.iter().find(|(option, _)| option == "resource");
                let params: Vec<_> = args.iter().map(|_| self.phases.slot()).collect();
                // A closure lets functions borrow `&[T]` or `&str` from owned values.
                let operation = if let Some((_, resource)) = resource {
                    let Expr::Path(resource) = resource else {
                        return Err(Error::new_spanned(
                            resource,
                            "expected a resource type path",
                        ));
                    };
                    let capture = self.phases.slot();
                    self.phases.wire.push(quote! {
                        let #capture = #builder.context().resource::<#resource>()?;
                        #builder.operation_binding(#slot, ::core::concat!(
                            ::core::module_path!(), "::",
                            ::core::stringify!(#function), "(",
                            ::core::stringify!(#resource), ")"
                        ))?;
                    });
                    quote!(move |#(#params),*| #function(#capture.as_ref() #(, #params)*))
                } else {
                    quote!(|#(#params),*| #function(#(#params),*))
                };
                self.phases.wire.push(quote! {
                    #builder.#define(#slot, (#(#args,)*), #operation)?;
                    #builder.__callable(#slot, ::core::concat!(
                        ::core::module_path!(), "::", ::core::stringify!(#function)
                    ))?;
                });
                Ok(quote!(#gw::Node<#ty>))
            }
            Kind::Conditional { ty, selector, arms } => {
                let selector = selector.render(names, &gw, &mut self.phases)?;
                let (patterns, alternatives): (Vec<_>, Vec<_>) = arms
                    .iter()
                    .map(|(pattern, value)| {
                        Ok((pattern, value.render(names, &gw, &mut self.phases)?))
                    })
                    .collect::<Result<Vec<_>>>()?
                    .into_iter()
                    .unzip();
                let indices = 0..patterns.len();
                let implementation = quote!(::core::concat!(
                    ::core::module_path!(),
                    "::match ",
                    ::core::stringify!(#(#patterns),*)
                ));
                let options = options(item, &gw, implementation, false)?;
                let annotations = annotations(item, &builder, slot, false)?;
                let cutoff = cutoff(item, &builder, slot)?;
                self.phases.declare.push(quote! {
                    let #slot = #builder.reserve::<#ty>(&#scope, #key, #name, #options)?;
                    #builder.__source_location(#slot, #source)?;
                    #annotations
                    #cutoff
                });
                self.phases.wire.push(quote! {
                    #builder.define_conditional(
                        #slot,
                        #selector,
                        [#(::core::convert::Into::<#gw::Node<#ty>>::into(#alternatives)),*],
                        |selector| match selector { #(#patterns => #indices,)* },
                    )?;
                });
                Ok(quote!(#gw::Node<#ty>))
            }
            Kind::Inline(Body { items, published }) => {
                let published_field = private_field("__gw_published", items);
                let inline_type = format_ident!("{owner_type}__{}", name.value());
                let module_id = private_field("__gw_id", items);
                let child = self.phases.slot();
                let annotations = annotations(item, &builder, &child, true)?;
                self.phases.declare.push(quote! {
                    let #child = #builder.module(&#scope, #key, #name, "inline@1")?;
                    #annotations
                });
                let (fields, values) = self.scope(
                    &inline_type,
                    &child,
                    names,
                    member_name.inline.as_ref().unwrap(),
                    items,
                    published,
                )?;
                let visibility = &self.visibility;
                self.phases.structs.push(quote! {
                    #[allow(non_camel_case_types)]
                    #visibility struct #inline_type {
                        #module_id: #gw::ModuleId,
                        #(#fields,)*
                    }
                    impl #inline_type {
                        pub fn module_id(&self) -> &#gw::ModuleId { &self.#module_id }
                        /// Targets published locally by this module, in declaration order.
                        pub fn published(&self) -> #gw::Targets { self.#published_field.clone() }
                    }
                });
                self.phases.finish.push(quote! {
                    let #slot = #inline_type { #module_id: #child.module_id().clone(), #(#values,)* };
                });
                Ok(quote!(#inline_type))
            }
            Kind::Instance(instance) => {
                let child = self.phases.slot();
                let annotations = annotations(item, &builder, &child, true)?;
                let ty = &instance.ty;
                let InstanceArgs {
                    config,
                    bindings,
                    captures,
                    ..
                } = instance.partition(names, &BTreeSet::new(), &mut self.phases)?;
                self.phases.declare.push(quote! {
                    #(#captures)*
                    let #child = #builder.module(&#scope, #key, #name, <#ty as #gw::ModuleDefinition>::DEFINITION)?;
                    #annotations
                    let #slot = <#ty as #gw::ModuleDefinition>::declare(#builder, #child, (#(#config,)*))?;
                });
                self.phases
                    .wire
                    .push(quote!(<#ty as #gw::ModuleDefinition>::bind(#builder, &#slot, (#(#bindings,)*))?;));
                Ok(quote!(#ty))
            }
            Kind::Collection {
                pattern,
                values,
                key: member_key,
                instance,
            } => {
                let collection = self.phases.slot();
                let annotations = annotations(item, &builder, &collection, true)?;
                let child = self.phases.slot();
                let key_slot = self.phases.slot();
                let member = self.phases.slot();
                let declared = self.phases.slot();
                let ty = &instance.ty;
                let mut pattern_names = PatternNames::default();
                pattern_names.visit_pat(pattern);
                let InstanceArgs {
                    config,
                    bindings,
                    captures,
                    keys,
                } = instance.partition(names, &pattern_names.0, &mut self.phases)?;
                let saved = self.phases.slot();
                let bind = quote! {
                    <#ty as #gw::ModuleDefinition>::bind(#builder, #member, (#(#bindings,)*))?;
                };
                let (before_loop, within_loop, wire) = if keys.is_empty() {
                    (
                        quote!(),
                        quote!(),
                        quote!(for (_, #member) in #slot.iter() { #bind }),
                    )
                } else {
                    (
                        quote!(let mut #saved = ::std::vec::Vec::new();),
                        quote!(#saved.push((#key_slot.key.clone(), (#(#keys,)*)));),
                        quote! {
                            for (#key_slot, (#(#keys,)*)) in #saved {
                                let #member = #slot.__build_member(&#key_slot)?;
                                #bind
                            }
                        },
                    )
                };
                self.phases.declare.push(quote! {
                    let #collection = #builder.collection(&#scope, #key, #name)?;
                    #annotations
                    let mut #declared = ::std::vec::Vec::new();
                    #before_loop
                    for #pattern in #values {
                        #(#captures)*
                        let #key_slot: #gw::graph::CollectionKey = ::core::convert::Into::into(#member_key);
                        #within_loop
                        let #child = #builder.module(&#collection, &#key_slot.key, &#key_slot.name, <#ty as #gw::ModuleDefinition>::DEFINITION)?;
                        let #member = <#ty as #gw::ModuleDefinition>::declare(#builder, #child, (#(#config,)*))?;
                        #declared.push((#key_slot.key, #member));
                    }
                    let #slot = #builder.collection_interfaces(&#collection, #declared)?;
                });
                self.phases.wire.push(wire);
                Ok(quote!(#gw::ModuleCollection<#ty>))
            }
        }
    }
}

fn check_no_options(item: &Item) -> Result<()> {
    if let Some((name, _)) = item.options.first() {
        return Err(Error::new(
            name.span(),
            "graph options apply to parameters, canonical nodes and modules",
        ));
    }
    Ok(())
}

fn annotations(item: &Item, builder: &Ident, target: &Ident, module: bool) -> Result<Tokens> {
    let mut fields = BTreeMap::new();
    for (field, expr) in &item.options {
        let name = field.to_string();
        if matches!(name.as_str(), "label" | "description") {
            if fields.insert(name, quote!(#expr)).is_some() {
                return Err(Error::new(field.span(), "duplicate graph option"));
            }
        } else if module {
            return Err(Error::new(field.span(), "unknown module graph option"));
        }
    }
    if fields.is_empty() && item.docs.is_none() {
        return Ok(quote!());
    }
    let label = fields.remove("label").unwrap_or_else(|| quote!(""));
    let docs = item
        .docs
        .as_ref()
        .map_or_else(|| quote!(""), |docs| quote!(#docs));
    let description = fields.remove("description").unwrap_or(docs);
    Ok(if module {
        quote!(#builder.annotate_module(&#target, #label, #description)?;)
    } else {
        quote!(#builder.annotate_node(#target, #label, #description)?;)
    })
}

/// Wire `#[graph(cutoff = true)]`.
fn cutoff(item: &Item, builder: &Ident, target: &Ident) -> Result<Tokens> {
    let Some((_, value)) = item.options.iter().find(|(option, _)| option == "cutoff") else {
        return Ok(quote!());
    };
    match value {
        Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Bool(enabled),
            ..
        }) => Ok(if enabled.value {
            quote!(#builder.cutoff(#target)?;)
        } else {
            quote!()
        }),
        _ => Err(Error::new_spanned(value, "expected `true` or `false`")),
    }
}

fn options(item: &Item, gw: &Tokens, implementation: Tokens, param: bool) -> Result<Tokens> {
    let public = !matches!(item.visibility, Visibility::Inherited);
    let docs = item
        .docs
        .as_ref()
        .map_or_else(|| quote!(""), |docs| quote!(#docs));
    let mut implementation = implementation;
    let mut fields = BTreeMap::from([("label", quote!("")), ("description", docs)]);
    let mut seen = BTreeSet::new();
    for (field, expr) in &item.options {
        let ident = field.to_string();
        if !seen.insert(ident.clone()) {
            return Err(Error::new(field.span(), "duplicate graph option"));
        }
        match ident.as_str() {
            "resource" if matches!(item.kind, Kind::Node { .. }) => {}
            "cutoff" if matches!(item.kind, Kind::Node { .. } | Kind::Conditional { .. }) => {}
            "implementation" => implementation = quote!(#expr),
            key if fields.contains_key(key) => *fields.get_mut(key).unwrap() = quote!(#expr),
            _ => return Err(Error::new(field.span(), "unknown graph option")),
        }
    }
    let node = quote!(#gw::graph::NodeOptions { implementation: #implementation, public: #public });
    if param {
        let [label, description] = ["label", "description"].map(|key| &fields[key]);
        Ok(
            quote!(#gw::graph::ParamOptions { node: #node, label: #label, description: #description }),
        )
    } else {
        Ok(node)
    }
}

#[derive(Default)]
struct PatternNames(BTreeSet<String>);

impl<'ast> Visit<'ast> for PatternNames {
    fn visit_pat_ident(&mut self, pattern: &'ast syn::PatIdent) {
        self.0.insert(readable(&pattern.ident).value());
        visit::visit_pat_ident(self, pattern);
    }
}

fn handle_path(expression: &Expr) -> Option<Reference> {
    match expression {
        Expr::Path(path) if path.qself.is_none() => Some(Reference {
            base: path.path.get_ident()?.clone(),
            fields: Vec::new(),
            member: None,
            keyed: false,
        }),
        Expr::Paren(paren) => handle_path(&paren.expr),
        Expr::Group(group) => handle_path(&group.expr),
        Expr::Field(field) => {
            let Member::Named(name) = &field.member else {
                return None;
            };
            let mut reference = handle_path(&field.base)?;
            let fields = reference
                .member
                .as_mut()
                .map_or(&mut reference.fields, |(_, fields)| fields);
            fields.push(name.clone());
            Some(reference)
        }
        Expr::Index(index) => {
            let mut reference = handle_path(&index.expr)?;
            if reference.member.is_some() {
                return None;
            }
            reference.member = Some((Selection::Key(index.index.clone()), Vec::new()));
            Some(reference)
        }
        _ => None,
    }
}

fn resolve_path(member: &MemberName, fields: &[Ident]) -> Result<Tokens> {
    let slot = &member.slot;
    if let Some(inline) = &member.inline
        && let Some((field, remaining)) = fields.split_first()
    {
        let child = inline
            .get(&readable(field).value())
            .filter(|child| child.exposed)
            .ok_or_else(|| {
                Error::new(field.span(), format!("unknown or private member {field}"))
            })?;
        return resolve_path(child, remaining);
    }
    Ok(quote!(#slot #(.#fields)*))
}

#[derive(Default)]
struct InstanceArgs {
    config: Vec<Tokens>,
    bindings: Vec<Tokens>,
    captures: Vec<Tokens>,
    keys: Vec<Ident>,
}

impl Instance {
    fn partition(
        &self,
        names: &Names,
        shadowed: &BTreeSet<String>,
        phases: &mut Phases,
    ) -> Result<InstanceArgs> {
        let mut args = InstanceArgs::default();
        for arg in &self.args {
            let reference = handle_path(arg).filter(|reference| {
                let name = readable(&reference.base).value();
                names.get(&name).is_some_and(|member| {
                    !shadowed.contains(&name)
                        && (member.value
                            || !reference.fields.is_empty()
                            || reference.member.is_some())
                })
            });
            if let Some(reference) = reference {
                let base = &names[&readable(&reference.base).value()];
                let path = resolve_path(base, &reference.fields)?;
                let binding = if let Some((Selection::Key(expr), members)) = reference.member {
                    if members.is_empty() {
                        return Err(Error::new_spanned(
                            expr,
                            "expected a public member after the key",
                        ));
                    }
                    let key = phases.slot();
                    args.captures.push(capture_key(&key, &expr));
                    args.keys.push(key.clone());
                    quote!(#path.__build_member(&#key)? #(.#members)*)
                } else {
                    path
                };
                args.config.push(quote!(()));
                args.bindings
                    .push(quote!(::core::convert::Into::into(#binding)));
            } else {
                args.config.push(quote!(#arg));
                args.bindings.push(quote!(()));
            }
        }
        Ok(args)
    }
}

impl Reference {
    fn render(&self, names: &Names, gw: &Tokens, phases: &mut Phases) -> Result<Tokens> {
        let base = names.get(&readable(&self.base).value()).ok_or_else(|| {
            Error::new(
                self.base.span(),
                format!("unknown dependency {}", self.base),
            )
        })?;
        let path = resolve_path(base, &self.fields)?;
        if let Some((selection, members)) = &self.member {
            if let Selection::Key(expr) = selection {
                let key = phases.slot();
                phases.declare.push(capture_key(&key, expr));
                return Ok(quote!(#path.__build_member(&#key)? #(.#members)*));
            }
            let item = internal("__gw_member");
            let projection = quote!(#path.project(|#item| ::core::convert::Into::<#gw::Node<_>>::into(#item #(.#members)*)));
            if self.keyed {
                return Ok(quote!(#projection.keyed()));
            }
            Ok(projection)
        } else {
            Ok(path)
        }
    }
}

fn capture_key(key: &Ident, expr: &Expr) -> Tokens {
    quote!(let #key = ::std::borrow::ToOwned::to_owned(::core::convert::AsRef::<str>::as_ref(&#expr));)
}
