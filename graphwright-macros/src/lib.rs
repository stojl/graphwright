use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{format_ident, quote};
use std::collections::{BTreeMap, BTreeSet};
use syn::{
    Attribute, Error, Expr, Ident, LitStr, Member, Pat, Path, Result, Token, Type, Visibility,
    braced, bracketed, parenthesized,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
    visit::{self, Visit},
};

mod keyword {
    syn::custom_keyword!(config);
    syn::custom_keyword!(input);
    syn::custom_keyword!(node);
    syn::custom_keyword!(module);
}

struct Definition {
    visibility: Visibility,
    name: Ident,
    key: Option<LitStr>,
    params: Vec<Parameter>,
    items: Vec<Item>,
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
        let visibility = input.parse()?;
        let name = input.parse()?;
        let key = stable_key(input)?;
        let params;
        parenthesized!(params in input);
        Ok(Self {
            visibility,
            name,
            key,
            params: params
                .parse_terminated(Parameter::parse, Token![,])?
                .into_iter()
                .collect(),
            items: parse_body(input)?,
        })
    }
}

struct Item {
    visibility: Visibility,
    name: Ident,
    key: Option<LitStr>,
    options: Vec<(Ident, Expr)>,
    kind: Kind,
}

enum Kind {
    Input {
        ty: Type,
        default: Option<Expr>,
    },
    Node {
        ty: Option<Type>,
        fallible: bool,
        function: Path,
        args: Vec<Reference>,
    },
    Inline(Vec<Item>),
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
    projection: Option<Vec<Ident>>,
    keyed: bool,
}

impl Parse for Reference {
    fn parse(input: ParseStream) -> Result<Self> {
        let base: Ident = input.parse()?;
        if base == "keyed" && input.peek(syn::token::Paren) {
            let body;
            parenthesized!(body in input);
            let mut reference: Self = body.parse()?;
            if !body.is_empty() || reference.projection.is_none() || reference.keyed {
                return Err(Error::new(
                    base.span(),
                    "keyed takes one wildcard projection",
                ));
            }
            reference.keyed = true;
            return Ok(reference);
        }
        let fields = parse_fields(input)?;
        let projection = if input.peek(syn::token::Bracket) {
            let wildcard;
            bracketed!(wildcard in input);
            wildcard.parse::<Token![*]>()?;
            if !wildcard.is_empty() {
                return Err(wildcard.error("expected a wildcard [*]"));
            }
            let members = parse_fields(input)?;
            if members.is_empty() {
                return Err(input.error("a wildcard must select a public member"));
            }
            Some(members)
        } else {
            None
        };
        Ok(Self {
            base,
            fields,
            projection,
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

fn parse_body(input: ParseStream) -> Result<Vec<Item>> {
    let body;
    braced!(body in input);
    let mut items = Vec::new();
    while !body.is_empty() {
        items.push(body.parse()?);
    }
    Ok(items)
}

fn stable_key(input: ParseStream) -> Result<Option<LitStr>> {
    if input.parse::<Option<Token![@]>>()?.is_some() {
        Ok(Some(input.parse()?))
    } else {
        Ok(None)
    }
}

impl Parse for Item {
    fn parse(input: ParseStream) -> Result<Self> {
        let options = input
            .call(Attribute::parse_outer)?
            .into_iter()
            .map(|attribute| {
                if !attribute.path().is_ident("graph") {
                    return Err(Error::new_spanned(attribute, "expected #[graph(...)]"));
                }
                attribute
                    .parse_args_with(Punctuated::<syn::MetaNameValue, Token![,]>::parse_terminated)
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .map(|option| {
                let name = option
                    .path
                    .get_ident()
                    .ok_or_else(|| Error::new_spanned(&option.path, "expected an option name"))?;
                Ok((name.clone(), option.value))
            })
            .collect::<Result<Vec<_>>>()?;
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
                kind,
            });
        }
        let fallible = input.parse::<Option<Token![try]>>()?.is_some();
        let kind_input = !fallible && input.parse::<Option<keyword::input>>()?.is_some();
        if !kind_input {
            input.parse::<keyword::node>()?;
        }
        let name: Ident = input.parse()?;
        let ty = if input.parse::<Option<Token![:]>>()?.is_some() {
            Some(input.parse()?)
        } else {
            None
        };
        let key = stable_key(input)?;
        let kind = if kind_input {
            let ty = ty.ok_or_else(|| Error::new(name.span(), "input requires a value type"))?;
            let default = if input.parse::<Option<Token![=]>>()?.is_some() {
                Some(input.parse()?)
            } else {
                None
            };
            Kind::Input { ty, default }
        } else {
            if ty.is_none() && !matches!(visibility, Visibility::Inherited) {
                return Err(Error::new(
                    name.span(),
                    "public nodes require an explicit result type",
                ));
            }
            input.parse::<Token![=]>()?;
            let function = input.call(Path::parse_mod_style)?;
            let args;
            parenthesized!(args in input);
            Kind::Node {
                ty,
                fallible,
                function,
                args: args
                    .parse_terminated(Reference::parse, Token![,])?
                    .into_iter()
                    .collect(),
            }
        };
        input.parse::<Token![;]>()?;
        Ok(Self {
            visibility,
            name,
            key,
            options,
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
    active: Ident,
    phases: Phases,
}

fn expand(definition: Definition) -> Result<Tokens> {
    let Definition {
        visibility,
        name,
        key,
        params,
        items,
    } = definition;
    let gw = graphwright_path();
    let builder = internal("__gw_builder");
    let scope = internal("__gw_scope");
    let active = internal("__gw_root");
    let interface = internal("__gw_interface");
    let incoming_args = internal("__gw_bindings");
    let defaults = internal("__gw_defaults");
    let root_key = key.unwrap_or_else(|| readable(&name));
    let name_string = readable(&name);
    let mut generator = Generator {
        gw: gw.clone(),
        visibility: visibility.clone(),
        builder: builder.clone(),
        active: active.clone(),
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
            generator
                .phases
                .declare
                .push(quote!(let #slot = #builder.incoming::<#ty>(&#scope, #text)?;));
            bind_statements.push(quote!(#builder.bind(#interface.__gw_incoming.#index, #passed)?;));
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
        generator.scope(&name, &scope, &incoming_names, &locals, &items, true)?;
    let Phases {
        structs,
        declare,
        wire,
        finish,
        ..
    } = generator.phases;
    Ok(quote! {
        #(#structs)*
        #visibility struct #name {
            __gw_id: #gw::ModuleId,
            __gw_incoming: (#(#incoming_types,)*),
            #(#fields,)*
        }

        impl #name {
            pub fn module_id(&self) -> &#gw::ModuleId { &self.__gw_id }

            pub fn build(#builder: &mut #gw::GraphBuilder, #(#build_params),*) -> #gw::Result<Self> {
                #builder.__default_build_version(concat!(env!("CARGO_PKG_NAME"), "@", env!("CARGO_PKG_VERSION")));
                let #scope = #builder.root(#root_key, #name_string, Self::__GW_DEFINITION)?;
                let #interface = Self::__gw_declare(#builder, #scope, (#(#config_values,)*))?;
                Self::__gw_bind(#builder, &#interface, (#(#binding_values,)*))?;
                Ok(#interface)
            }

            #[doc(hidden)]
            pub const __GW_DEFINITION: &'static str = concat!(module_path!(), "::", #name_string);

            #[doc(hidden)]
            #[allow(unused_variables)]
            pub fn __gw_declare(
                #builder: &mut #gw::GraphBuilder,
                #scope: #gw::graph::Module,
                #defaults: (#(#config_types,)*),
            ) -> #gw::Result<Self> {
                #builder.__check_template(&#scope)?;
                let (#(#config_pattern,)*) = #defaults;
                let #active = #scope.is_root();
                #(#declare)*
                #(#wire)*
                #(#finish)*
                Ok(Self {
                    __gw_id: #scope.module_id().clone(),
                    __gw_incoming: (#(#incoming_slots,)*),
                    #(#field_values,)*
                })
            }

            #[doc(hidden)]
            pub fn __gw_bind(
                #builder: &mut #gw::GraphBuilder,
                #interface: &Self,
                #incoming_args: (#(#binding_types,)*),
            ) -> #gw::Result<()> {
                let (#(#binding_pattern,)*) = #incoming_args;
                #(#bind_statements)*
                Ok(())
            }
        }
    })
}

impl Generator {
    fn names(&mut self, items: &[Item]) -> Result<Names> {
        let mut locals = Names::new();
        for item in items {
            let text = readable(&item.name).value();
            if text == "__gw_id" || text == "__gw_incoming" {
                return Err(Error::new(
                    item.name.span(),
                    "name is reserved by the module interface",
                ));
            }
            if locals.contains_key(&text) {
                return Err(Error::new(item.name.span(), "duplicate module member"));
            }
            let inline = match &item.kind {
                Kind::Inline(items) => Some(self.names(items)?),
                _ => None,
            };
            locals.insert(
                text,
                MemberName {
                    slot: self.phases.slot(),
                    inline,
                    exposed: !matches!(item.visibility, Visibility::Inherited),
                    value: matches!(item.kind, Kind::Input { .. } | Kind::Node { .. }),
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
        reachable: bool,
    ) -> Result<(Vec<Tokens>, Vec<Tokens>)> {
        let mut names = outer.clone();
        names.extend(locals.clone());
        let mut fields = Vec::new();
        let mut values = Vec::new();
        for item in items {
            let name = &item.name;
            let public = !matches!(item.visibility, Visibility::Inherited);
            let ty = self.item(owner_type, scope, &names, item, reachable && public)?;
            if public {
                let visibility = &item.visibility;
                let slot = &names[&readable(name).value()].slot;
                fields.push(quote!(#visibility #name: #ty));
                values.push(quote!(#name: #slot));
            }
        }
        Ok((fields, values))
    }

    fn item(
        &mut self,
        owner_type: &Ident,
        scope: &Ident,
        names: &Names,
        item: &Item,
        reachable: bool,
    ) -> Result<Tokens> {
        let gw = self.gw.clone();
        let builder = self.builder.clone();
        let active = &self.active;
        let name = readable(&item.name);
        let key = item.key.as_ref().unwrap_or(&name);
        let member_name = &names[&name.value()];
        let slot = &member_name.slot;
        match &item.kind {
            Kind::Input { ty, default } => {
                let default = default
                    .as_ref()
                    .map_or_else(|| quote!(None), |expr| quote!(Some(#expr)));
                let options = options(item, &gw, quote!("input@1"), quote!(false), true)?;
                self.phases.declare.push(quote! {
                    let #slot = #builder.input::<#ty>(&#scope, #key, #name, #default, #options)?;
                });
                Ok(quote!(#gw::Input<#ty>))
            }
            Kind::Node {
                ty,
                fallible,
                function,
                args,
            } => {
                let args = args
                    .iter()
                    .map(|reference| reference.render(names, &gw))
                    .collect::<Result<Vec<_>>>()?;
                let output = if reachable {
                    quote!(#active)
                } else {
                    quote!(false)
                };
                let implementation = quote!(concat!(
                    module_path!(),
                    "::",
                    stringify!(#function),
                    "@",
                    env!("CARGO_PKG_VERSION")
                ));
                let options = options(item, &gw, implementation, output, false)?;
                let reserve = ty
                    .as_ref()
                    .map_or_else(|| quote!(reserve), |ty| quote!(reserve::<#ty>));
                self.phases.declare.push(quote! {
                    let #slot = #builder.#reserve(&#scope, #key, #name, #options)?;
                });
                let define = if *fallible {
                    quote!(try_define)
                } else {
                    quote!(define)
                };
                self.phases
                    .wire
                    .push(quote!(#builder.#define(#slot, (#(#args,)*), #function)?;));
                Ok(quote!(#gw::Node<#ty>))
            }
            Kind::Inline(items) => {
                check_no_options(item)?;
                let inline_type = format_ident!("{owner_type}__{}", name.value());
                let child = self.phases.slot();
                self.phases.declare.push(quote! {
                    let #child = #builder.module(&#scope, #key, #name, "inline@1")?;
                });
                let (fields, values) = self.scope(
                    &inline_type,
                    &child,
                    names,
                    member_name.inline.as_ref().unwrap(),
                    items,
                    reachable,
                )?;
                let visibility = &self.visibility;
                self.phases.structs.push(quote! {
                    #[allow(non_camel_case_types)]
                    #visibility struct #inline_type {
                        __gw_id: #gw::ModuleId,
                        #(#fields,)*
                    }
                    impl #inline_type {
                        pub fn module_id(&self) -> &#gw::ModuleId { &self.__gw_id }
                    }
                });
                self.phases.finish.push(quote! {
                    let #slot = #inline_type { __gw_id: #child.module_id().clone(), #(#values,)* };
                });
                Ok(quote!(#inline_type))
            }
            Kind::Instance(instance) => {
                check_no_options(item)?;
                let child = self.phases.slot();
                let ty = &instance.ty;
                let (config, bindings) = instance.partition(names, &BTreeSet::new())?;
                self.phases.declare.push(quote! {
                    let #child = #builder.module(&#scope, #key, #name, #ty::__GW_DEFINITION)?;
                    let #slot = #ty::__gw_declare(#builder, #child, (#(#config,)*))?;
                });
                self.phases
                    .wire
                    .push(quote!(#ty::__gw_bind(#builder, &#slot, (#(#bindings,)*))?;));
                Ok(quote!(#ty))
            }
            Kind::Collection {
                pattern,
                values,
                key: member_key,
                instance,
            } => {
                check_no_options(item)?;
                let collection = self.phases.slot();
                let child = self.phases.slot();
                let key_slot = self.phases.slot();
                let member = self.phases.slot();
                let ty = &instance.ty;
                let mut pattern_names = PatternNames::default();
                pattern_names.visit_pat(pattern);
                let (config, bindings) = instance.partition(names, &pattern_names.0)?;
                self.phases.declare.push(quote! {
                    let #collection = #builder.collection(&#scope, #key, #name)?;
                    let mut #slot = #gw::ModuleCollection::<#ty>::__new(&#collection);
                    for #pattern in #values {
                        let #key_slot: #gw::graph::CollectionKey = ::core::convert::Into::into(#member_key);
                        let #child = #builder.module(&#collection, &#key_slot.key, &#key_slot.name, #ty::__GW_DEFINITION)?;
                        let #member = #ty::__gw_declare(#builder, #child, (#(#config,)*))?;
                        #slot.__push(#key_slot.key, #member);
                    }
                });
                self.phases.wire.push(quote! {
                    for (_, #member) in #slot.iter() {
                        #ty::__gw_bind(#builder, #member, (#(#bindings,)*))?;
                    }
                });
                Ok(quote!(#gw::ModuleCollection<#ty>))
            }
        }
    }
}

fn check_no_options(item: &Item) -> Result<()> {
    if let Some((name, _)) = item.options.first() {
        return Err(Error::new(
            name.span(),
            "graph options apply to inputs and nodes",
        ));
    }
    Ok(())
}

fn options(
    item: &Item,
    gw: &Tokens,
    implementation: Tokens,
    output: Tokens,
    input: bool,
) -> Result<Tokens> {
    let public = !matches!(item.visibility, Visibility::Inherited);
    let name = readable(&item.name);
    let mut node = BTreeMap::from([
        ("implementation", implementation),
        ("policy", quote!(#gw::value::Policy::EXACT)),
        ("output", output),
    ]);
    let mut fields = BTreeMap::from([("label", quote!(#name)), ("description", quote!(""))]);
    let mut seen = BTreeSet::new();
    for (field, expr) in &item.options {
        let ident = field.to_string();
        if !seen.insert(ident.clone()) {
            return Err(Error::new(field.span(), "duplicate graph option"));
        }
        match ident.as_str() {
            "output" if input => {
                return Err(Error::new(field.span(), "inputs cannot be marked outputs"));
            }
            key if node.contains_key(key) => *node.get_mut(key).unwrap() = quote!(#expr),
            key if input && fields.contains_key(key) => {
                *fields.get_mut(key).unwrap() = quote!(#expr)
            }
            _ => return Err(Error::new(field.span(), "unknown graph option")),
        }
    }
    let [implementation, policy, output] =
        ["implementation", "policy", "output"].map(|key| &node[key]);
    let node = quote!(#gw::graph::NodeOptions { implementation: #implementation, policy: #policy, public: #public, output: #output });
    if input {
        let [label, description] = ["label", "description"].map(|key| &fields[key]);
        Ok(
            quote!(#gw::graph::InputOptions { node: #node, label: #label, description: #description }),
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

fn handle_path(expression: &Expr, fields: &mut Vec<Ident>) -> Option<Ident> {
    match expression {
        Expr::Path(path) if path.qself.is_none() => path.path.get_ident().cloned(),
        Expr::Paren(paren) => handle_path(&paren.expr, fields),
        Expr::Group(group) => handle_path(&group.expr, fields),
        Expr::Field(field) => {
            let Member::Named(name) = &field.member else {
                return None;
            };
            let base = handle_path(&field.base, fields)?;
            fields.push(name.clone());
            Some(base)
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

impl Instance {
    fn partition(
        &self,
        names: &Names,
        shadowed: &BTreeSet<String>,
    ) -> Result<(Vec<Tokens>, Vec<Tokens>)> {
        let entries = self
            .args
            .iter()
            .map(|arg| {
                let mut fields = Vec::new();
                if let Some(base) = handle_path(arg, &mut fields) {
                    let name = readable(&base).value();
                    if let Some(member) = names.get(&name).filter(|member| {
                        !shadowed.contains(&name) && (member.value || !fields.is_empty())
                    }) {
                        let reference = resolve_path(member, &fields)?;
                        return Ok((quote!(()), quote!(::core::convert::Into::into(#reference))));
                    }
                }
                Ok((quote!(#arg), quote!(())))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(entries.into_iter().unzip())
    }
}

impl Reference {
    fn render(&self, names: &Names, gw: &Tokens) -> Result<Tokens> {
        let base = names.get(&readable(&self.base).value()).ok_or_else(|| {
            Error::new(
                self.base.span(),
                format!("unknown dependency {}", self.base),
            )
        })?;
        let path = resolve_path(base, &self.fields)?;
        if let Some(members) = &self.projection {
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
