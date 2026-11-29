//! `#[derive(TfSchema)]` and `#[derive(TfResource)]` for `terracrab`, see `terracrab::schema` for the
//! attributes.

use darling::util::{Flag, Override};
use darling::{FromDeriveInput, FromField, FromMeta, FromVariant, ast};
use ident_case::RenameRule;
use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Attribute, DeriveInput, Ident, parse_macro_input};

#[derive(FromDeriveInput)]
#[darling(
    attributes(tf),
    forward_attrs(doc, serde),
    supports(struct_named, enum_unit, enum_newtype, enum_named)
)]
struct Input {
    ident: Ident,
    vis: syn::Visibility,
    generics: syn::Generics,
    data: ast::Data<Variant, Field>,
    attrs: Vec<Attribute>,
    #[darling(default)]
    version: i64,
    /// Unit enums only: encode as a number instead of a string.
    number: Flag,
    /// `TfResource` only: the resource type name.
    name: Option<String>,
}

#[derive(FromVariant)]
#[darling(attributes(tf), forward_attrs(doc, serde))]
struct Variant {
    ident: Ident,
    fields: ast::Fields<Field>,
    attrs: Vec<Attribute>,
}

#[derive(FromField)]
#[darling(attributes(tf), forward_attrs(doc, serde))]
struct Field {
    ident: Option<Ident>,
    ty: syn::Type,
    attrs: Vec<Attribute>,
    required: Flag,
    optional: Flag,
    computed: Flag,
    sensitive: Flag,
    write_only: Flag,
    requires_replace: Flag,
    unknown_on_update: Flag,
    nested: Flag,
    block: Option<Override<BlockOptions>>,
    deprecated: Option<String>,
    default: Option<DefaultValue>,
    validate: Option<Validator>,
}

#[derive(FromMeta, Default, Clone)]
struct BlockOptions {
    min_items: Option<i64>,
    max_items: Option<i64>,
}

/// `default = <expr>`, kept as written: darling would parse string literals as code.
struct DefaultValue(syn::Expr);

/// `validate = path::to::function`.
struct Validator(syn::Path);

/// The serde attributes that decide whether and under which name an item is (de)serialized.
#[derive(Default)]
struct Serde {
    skip: bool,
    rename: Option<String>,
    rename_all: Option<RenameRule>,
}

/// Where serde attributes appear, which decides what's allowed.
#[derive(Clone, Copy, PartialEq)]
enum Position {
    Struct,
    Enum,
    Field,
    Variant,
}

/// Which derive is expanding.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Schema,
    Resource,
}

/// One field's schema entry.
enum Expanded {
    Attribute(TokenStream),
    Block(TokenStream),
}

/// What a struct derive generates, collected field by field.
#[derive(Default)]
struct Generated {
    attributes: Vec<TokenStream>,
    blocks: Vec<TokenStream>,
    checks: Vec<TokenStream>,
    /// Statements adding `requires_replace` paths to `paths`.
    replace: Vec<TokenStream>,
    validations: Vec<TokenStream>,
    paths: Vec<TokenStream>,
    // `TfResource` only.
    unknown_on_update: Vec<String>,
    defaults: Vec<TokenStream>,
}

impl FromMeta for DefaultValue {
    fn from_expr(expr: &syn::Expr) -> darling::Result<Self> {
        Ok(Self(expr.clone()))
    }
}

impl FromMeta for Validator {
    fn from_expr(expr: &syn::Expr) -> darling::Result<Self> {
        match expr {
            syn::Expr::Path(path) => Ok(Self(path.path.clone())),
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(path),
                ..
            }) => Ok(Self(path.parse()?)),
            _ => Err(
                darling::Error::custom("expected the path of a validator function").with_span(expr),
            ),
        }
    }
}

#[proc_macro_derive(TfSchema, attributes(tf))]
pub fn derive_tf_schema(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    derive(parse_macro_input!(input as DeriveInput), Kind::Schema)
}

#[proc_macro_derive(TfResource, attributes(tf))]
pub fn derive_tf_resource(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    derive(parse_macro_input!(input as DeriveInput), Kind::Resource)
}

fn derive(input: DeriveInput, kind: Kind) -> proc_macro::TokenStream {
    match expand(&input, kind) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.write_errors().into(),
    }
}

fn expand(input: &DeriveInput, kind: Kind) -> darling::Result<TokenStream> {
    let input = Input::from_derive_input(input)?;
    if !input.generics.params.is_empty() {
        return Err(
            darling::Error::custom("TfSchema can't be derived for generic types")
                .with_span(&input.generics),
        );
    }
    match (kind, &input.name) {
        (Kind::Schema, Some(_)) => {
            return Err(darling::Error::custom(
                "`name` is for resources, use `#[derive(TfResource)]`",
            )
            .with_span(&input.ident));
        }
        (Kind::Resource, None) => {
            return Err(darling::Error::custom(
                "add the resource type name: `#[tf(name = \"provider_thing\")]`",
            )
            .with_span(&input.ident));
        }
        (Kind::Resource, Some(name)) if !valid_attribute_name(name) => {
            return Err(darling::Error::custom(format!(
                "{name:?} isn't a valid resource type name: use lowercase letters, digits and underscores"
            ))
            .with_span(&input.ident));
        }
        _ => {}
    }
    match &input.data {
        ast::Data::Struct(fields) => {
            if input.number.is_present() {
                return Err(
                    darling::Error::custom("`number` only applies to unit enums")
                        .with_span(&input.ident),
                );
            }
            expand_struct(&input, &fields.fields, kind)
        }
        ast::Data::Enum(_) if kind == Kind::Resource => {
            Err(darling::Error::custom("resources must be structs").with_span(&input.ident))
        }
        ast::Data::Enum(variants) => expand_enum(&input, variants),
    }
}

fn expand_struct(input: &Input, fields: &[Field], kind: Kind) -> darling::Result<TokenStream> {
    let mut errors = darling::Error::accumulator();
    errors.handle(check_serde(&input.attrs, Position::Struct));

    let mut generated = Generated::default();
    for field in fields {
        let Some(serde) = errors.handle(check_serde(&field.attrs, Position::Field)) else {
            continue;
        };
        if !serde.skip {
            errors.handle(expand_struct_field(field, kind, &mut generated));
        }
    }
    errors.finish()?;

    let validations = &generated.validations;
    let mut tokens = object_impls(
        input,
        &generated.attributes,
        &generated.blocks,
        &generated.replace,
        &generated.checks,
    );
    tokens.extend(support_impls(
        input,
        quote!(#(#validations)*),
        &generated.paths,
    ));
    if kind == Kind::Resource {
        tokens.extend(resource_impls(input, &generated));
    }
    Ok(tokens)
}

/// A struct field: its schema entry, validation, typed path and, for resources, plan behaviour.
fn expand_struct_field(
    field: &Field,
    kind: Kind,
    generated: &mut Generated,
) -> darling::Result<()> {
    let ident = field.ident.as_ref().expect("named fields");
    let name = field_name(field);
    let ty = &field.ty;
    let krate = quote!(::terracrab);

    if !valid_attribute_name(&name) {
        return Err(invalid_name(&name, field));
    }
    if kind == Kind::Schema && (field.default.is_some() || field.unknown_on_update.is_present()) {
        return Err(darling::Error::custom(
            "`default` and `unknown_on_update` only work on top level attributes of a `#[derive(TfResource)]`",
        )
        .with_span(ident));
    }

    let entry = expand_field(field, &name, &mut generated.checks)?;
    let is_block = matches!(entry, Expanded::Block(_));
    match entry {
        Expanded::Attribute(tokens) => generated.attributes.push(tokens),
        Expanded::Block(tokens) => generated.blocks.push(tokens),
    }
    generated.replace.push(replace_paths(field, &[&name]));
    if is_block && field.validate.is_some() {
        return Err(
            darling::Error::custom("validate the attributes inside the block instead")
                .with_span(ident),
        );
    }
    generated.validations.push(field_validation(
        field,
        &name,
        quote!(&self.#ident),
        quote!(path.clone().then(#name)),
    ));
    generated.paths.push(quote! {
        pub fn #ident(self) -> <#ty as #krate::diagnostics::PathOf>::Path {
            ::std::convert::From::from(self.0.then(#name))
        }
    });

    if kind == Kind::Resource {
        expand_resource_field(field, ident, &name, generated)?;
    }
    Ok(())
}

/// Runs a field's validator, then validates whatever is nested in it. `value` is a reference to the field, `path`
/// its attribute path.
fn field_validation(
    field: &Field,
    name: &str,
    value: TokenStream,
    path: TokenStream,
) -> TokenStream {
    let krate = quote!(::terracrab);
    let validator = field.validate.as_ref().map(|Validator(validator)| {
        quote_spanned! {validator.span()=>
            #krate::schema::check(#value, #name, &#path, diagnostics, |value| #validator(value));
        }
    });
    quote! {
        #validator
        #krate::schema::Validate::validate_at(#value, &#path, diagnostics);
    }
}

/// Defaults and `unknown_on_update` for a top level resource attribute.
fn expand_resource_field(
    field: &Field,
    ident: &Ident,
    name: &str,
    generated: &mut Generated,
) -> darling::Result<()> {
    let ty = &field.ty;
    let krate = quote!(::terracrab);
    let computed = field.computed.is_present() || field.default.is_some();
    if field.block.is_some() || !computed {
        if field.unknown_on_update.is_present() {
            return Err(
                darling::Error::custom("`unknown_on_update` needs a computed attribute")
                    .with_span(ident),
            );
        }
        return Ok(());
    }

    if field.unknown_on_update.is_present() {
        generated.unknown_on_update.push(name.to_owned());
    }
    if let Some(DefaultValue(expr)) = &field.default {
        let inner = quote!(<#ty as #krate::schema::IsAttr>::Inner);
        // A path is a function returning the default, anything else is the default itself.
        let value = match expr {
            syn::Expr::Path(path) => quote_spanned!(expr.span()=> #path()),
            expr => quote_spanned!(expr.span()=> #expr),
        };
        generated.defaults.push(quote! {
            if config.attribute(#name).is_none_or(|value| value.is_nil()) {
                let value: #inner = ::std::convert::Into::into(#value);
                self.#ident = #krate::value::Attr::Known(value);
            }
        });
    }
    Ok(())
}

/// Unit enums become a string (or, with `#[tf(number)]`, a number). Enums whose variants carry data become an
/// object with one optional attribute per variant, of which exactly one is set, matching serde's externally tagged
/// representation.
fn expand_enum(input: &Input, variants: &[Variant]) -> darling::Result<TokenStream> {
    // Variant names depend on the container's attributes, so their errors would only be noise if those are invalid.
    let container = check_serde(&input.attrs, Position::Enum)?;
    let mut errors = darling::Error::accumulator();
    let krate = quote!(::terracrab);
    let ident = &input.ident;

    let units = variants.iter().filter(|v| v.fields.is_unit()).count();
    if units == variants.len() {
        let ty = if input.number.is_present() {
            quote!(#krate::value::Type::Number)
        } else {
            quote!(#krate::value::Type::String)
        };
        errors.finish()?;
        return Ok(quote! {
            impl #krate::schema::TfType for #ident {
                fn tf_type() -> #krate::value::Type {
                    #ty
                }
            }

            impl #krate::schema::Validate for #ident {
                fn validate_at(
                    &self,
                    _path: &#krate::proto::tfplugin6::AttributePath,
                    _diagnostics: &mut #krate::diagnostics::Diagnostics,
                ) {
                }
            }

            impl #krate::schema::FieldValue for #ident {
                type Inner = Self;

                fn known_value(&self) -> ::std::option::Option<&Self> {
                    ::std::option::Option::Some(self)
                }
            }

            impl #krate::diagnostics::PathOf for #ident {
                type Path = #krate::proto::tfplugin6::AttributePath;
            }
        });
    }
    if input.number.is_present() {
        errors.push(
            darling::Error::custom("`number` only applies to unit enums").with_span(&input.ident),
        );
    }
    if units > 0 {
        errors.push(
            darling::Error::custom(
                "mix of unit variants and variants with data: Terraform has no representation for this, give every \
                 variant data or none",
            )
            .with_span(&input.ident),
        );
    }

    let mut attributes = Vec::new();
    let mut validations = Vec::new();
    let mut paths = Vec::new();
    let mut replace = Vec::new();
    for variant in variants.iter().filter(|variant| !variant.fields.is_unit()) {
        let Some(serde) = errors.handle(check_serde(&variant.attrs, Position::Variant)) else {
            continue;
        };
        if serde.skip {
            continue;
        }
        let name = match (serde.rename, &container.rename_all) {
            (Some(name), _) => name,
            (None, Some(rule)) => rule.apply_to_variant(variant.ident.to_string()),
            (None, None) => variant.ident.to_string(),
        };
        if !valid_attribute_name(&name) {
            errors.push(
                darling::Error::custom(format!(
                    "variant name {name:?} isn't a valid Terraform attribute name, add \
                     `#[serde(rename_all = \"snake_case\")]` to the enum"
                ))
                .with_span(&variant.ident),
            );
            continue;
        }
        if let Some(tokens) = errors.handle(expand_variant(variant, &name)) {
            attributes.push(tokens);
        }
        replace.extend(variant_replace_paths(variant, &name));
        if let Some((validation, path)) = errors.handle(variant_support(variant, &name)) {
            validations.push(validation);
            paths.push(path);
        }
    }
    errors.finish()?;

    let mut tokens = object_impls(input, &attributes, &[], &replace, &[]);
    let body = quote! {
        #[allow(unreachable_patterns)]
        match self {
            #(#validations)*
            _ => {}
        }
    };
    tokens.extend(support_impls(input, body, &paths));
    Ok(tokens)
}

/// The match arm validating one data carrying variant, and its typed path method.
fn variant_support(variant: &Variant, name: &str) -> darling::Result<(TokenStream, TokenStream)> {
    let krate = quote!(::terracrab);
    let ident = &variant.ident;
    let method = format_ident!("{}", name);
    let path = quote!(path.clone().then(#name));
    match variant.fields.style {
        ast::Style::Tuple => {
            let [field] = variant.fields.fields.as_slice() else {
                unreachable!("supports(enum_newtype)");
            };
            let ty = &field.ty;
            Ok((
                quote! {
                    Self::#ident(value) => #krate::schema::Validate::validate_at(value, &#path, diagnostics),
                },
                quote! {
                    pub fn #method(self) -> <#ty as #krate::diagnostics::PathOf>::Path {
                        ::std::convert::From::from(self.0.then(#name))
                    }
                },
            ))
        }
        ast::Style::Struct => {
            let mut bindings = Vec::new();
            let mut checks = Vec::new();
            for field in &variant.fields.fields {
                if check_serde(&field.attrs, Position::Field)?.skip {
                    continue;
                }
                let binding = field.ident.as_ref().expect("named fields");
                let field_name = field_name(field);
                bindings.push(binding);
                checks.push(field_validation(
                    field,
                    &field_name,
                    quote!(#binding),
                    quote!(path.clone().then(#name).then(#field_name)),
                ));
            }
            Ok((
                quote! {
                    Self::#ident { #(#bindings,)* .. } => {
                        #(#checks)*
                    }
                },
                quote! {
                    pub fn #method(self) -> #krate::proto::tfplugin6::AttributePath {
                        self.0.then(#name)
                    }
                },
            ))
        }
        ast::Style::Unit => unreachable!("unit variants are rejected before"),
    }
}

/// The attribute of one data carrying variant: always optional, exactly one of them is set.
fn expand_variant(variant: &Variant, name: &str) -> darling::Result<TokenStream> {
    let krate = quote!(::terracrab);
    let proto = quote!(#krate::proto::tfplugin6::schema);
    let description = description(&variant.attrs);

    let attribute_type = match variant.fields.style {
        ast::Style::Tuple => {
            let [field] = variant.fields.fields.as_slice() else {
                unreachable!("supports(enum_newtype)");
            };
            let ty = &field.ty;
            let no_blocks = no_blocks(ty);
            quote!({
                #no_blocks
                #krate::schema::attribute_type::<#ty>(#name)
            })
        }
        ast::Style::Struct => {
            let mut errors = darling::Error::accumulator();
            let mut attributes = Vec::new();
            let mut checks = Vec::new();
            for field in &variant.fields.fields {
                let Some(serde) = errors.handle(check_serde(&field.attrs, Position::Field)) else {
                    continue;
                };
                if serde.skip {
                    continue;
                }
                if field.default.is_some() || field.unknown_on_update.is_present() {
                    errors.push(
                        darling::Error::custom(
                            "`default` and `unknown_on_update` only work on top level attributes of a \
                             `#[derive(TfResource)]`",
                        )
                        .with_span(field.ident.as_ref().expect("named fields")),
                    );
                    continue;
                }
                let name = field_name(field);
                if !valid_attribute_name(&name) {
                    errors.push(invalid_name(&name, field));
                    continue;
                }
                match errors.handle(expand_field(field, &name, &mut checks)) {
                    Some(Expanded::Attribute(tokens)) => attributes.push(tokens),
                    Some(Expanded::Block(_)) => errors.push(
                        darling::Error::custom(
                            "struct variants are nested attributes, which can't contain blocks",
                        )
                        .with_span(field.ident.as_ref().expect("named fields")),
                    ),
                    None => {}
                }
            }
            errors.finish()?;
            let nested = quote! {
                ::std::option::Option::Some({
                    #(#checks)*
                    #proto::Object {
                        attributes: ::std::vec![#(#attributes),*],
                        nesting: #proto::object::NestingMode::Single.into(),
                        ..::std::default::Default::default()
                    }
                })
            };
            quote!(#proto::Attribute { nested_type: #nested, ..::std::default::Default::default() })
        }
        ast::Style::Unit => unreachable!("unit variants are rejected before"),
    };

    Ok(quote! {
        #proto::Attribute {
            name: ::std::string::String::from(#name),
            description: ::std::string::String::from(#description),
            optional: true,
            ..#attribute_type
        }
    })
}

/// `TfSchema`, `TfType` and the nesting impls of a type encoded as an object.
fn object_impls(
    input: &Input,
    attributes: &[TokenStream],
    blocks: &[TokenStream],
    replace: &[TokenStream],
    checks: &[TokenStream],
) -> TokenStream {
    let ident = &input.ident;
    let version = input.version;
    let has_blocks = !blocks.is_empty();
    let description = description(&input.attrs);
    let krate = quote!(::terracrab);
    let proto = quote!(#krate::proto::tfplugin6::schema);

    quote! {
        impl #krate::schema::TfSchema for #ident {
            const VERSION: i64 = #version;

            fn block() -> #proto::Block {
                #(#checks)*
                #proto::Block {
                    attributes: ::std::vec![#(#attributes),*],
                    block_types: ::std::vec![#(#blocks),*],
                    description: ::std::string::String::from(#description),
                    ..::std::default::Default::default()
                }
            }
        }

        impl #krate::schema::TfType for #ident {
            const HAS_BLOCKS: bool = #has_blocks;

            fn tf_type() -> #krate::value::Type {
                let block = <Self as #krate::schema::TfSchema>::block();
                #krate::value::Type::implied_by_block(&block).expect("derived schemas imply a type")
            }

            fn replace_paths() -> ::std::vec::Vec<::std::vec::Vec<&'static str>> {
                #[allow(unused_mut)]
                let mut paths = ::std::vec::Vec::new();
                #(#replace)*
                paths
            }

            fn nested_object(field: &str) -> ::std::option::Option<#proto::Object> {
                ::std::option::Option::Some(#krate::schema::nested_object::<Self>(field))
            }
        }

        impl #krate::schema::BlockNesting for #ident {
            type Item = Self;
            const NESTING: #proto::nested_block::NestingMode = #proto::nested_block::NestingMode::Single;
        }

    }
}

/// `Validate`, `FieldValue` and the typed path type of a type encoded as an object.
fn support_impls(input: &Input, validate_body: TokenStream, paths: &[TokenStream]) -> TokenStream {
    let (ident, vis) = (&input.ident, &input.vis);
    let krate = quote!(::terracrab);
    let proto = quote!(#krate::proto::tfplugin6);
    let path = format_ident!("{ident}Path");
    let path_doc = format!("Typed attribute paths into [`{ident}`].");

    quote! {
        impl #krate::schema::Validate for #ident {
            // Validators are called through a closure, so `fn(&str)` also takes a `&String` field.
            #[allow(clippy::redundant_closure)]
            fn validate_at(
                &self,
                path: &#proto::AttributePath,
                diagnostics: &mut #krate::diagnostics::Diagnostics,
            ) {
                #validate_body
            }
        }

        impl #krate::schema::FieldValue for #ident {
            type Inner = Self;

            fn known_value(&self) -> ::std::option::Option<&Self> {
                ::std::option::Option::Some(self)
            }
        }

        #[doc = #path_doc]
        #[allow(dead_code)]
        #vis struct #path(#proto::AttributePath);

        #[allow(dead_code)]
        impl #path {
            #(#paths)*
        }

        impl ::std::convert::From<#proto::AttributePath> for #path {
            fn from(path: #proto::AttributePath) -> Self {
                Self(path)
            }
        }

        impl ::std::convert::From<#path> for #proto::AttributePath {
            fn from(path: #path) -> Self {
                path.0
            }
        }

        impl #krate::diagnostics::PathOf for #ident {
            type Path = #path;
        }
    }
}

/// Implements the resource's declarative planning rules.
fn resource_impls(input: &Input, generated: &Generated) -> TokenStream {
    let krate = quote!(::terracrab);
    let Generated {
        unknown_on_update,
        defaults,
        ..
    } = generated;
    let ident = &input.ident;
    let name = input.name.as_deref().unwrap_or_default();
    quote! {
        impl #krate::schema::TfResource for #ident {
            const TYPE_NAME: &'static str = #name;
            const UNKNOWN_ON_UPDATE: &'static [&'static str] = &[#(#unknown_on_update),*];

            #[allow(unused_variables)]
            fn apply_defaults(&mut self, config: &#krate::value::Value) {
                #(#defaults)*
            }

        }
    }
}

/// Fails to compile when a type with nested blocks is used as a nested attribute.
fn no_blocks(ty: &syn::Type) -> TokenStream {
    quote_spanned! {ty.span()=>
        const {
            ::std::assert!(
                !<#ty as ::terracrab::schema::TfType>::HAS_BLOCKS,
                "nested attributes can't contain blocks: make this field a `#[tf(block)]` or remove the blocks \
                 inside its type",
            );
        }
    }
}

/// Statements adding the `requires_replace` paths of a field to `paths`, below `prefix`: the field itself and
/// whatever its type marks.
fn replace_paths(field: &Field, prefix: &[&str]) -> TokenStream {
    let krate = quote!(::terracrab);
    let ty = &field.ty;
    let itself = field
        .requires_replace
        .is_present()
        .then(|| quote!(paths.push(::std::vec![#(#prefix),*]);));
    quote! {
        #itself
        for path in <#ty as #krate::schema::TfType>::replace_paths() {
            paths.push([&[#(#prefix),*][..], &path].concat());
        }
    }
}

/// The `requires_replace` paths of a data carrying variant.
fn variant_replace_paths(variant: &Variant, name: &str) -> Vec<TokenStream> {
    match variant.fields.style {
        ast::Style::Tuple => variant
            .fields
            .fields
            .iter()
            .map(|field| replace_paths(field, &[name]))
            .collect(),
        ast::Style::Struct => variant
            .fields
            .fields
            .iter()
            .filter(|field| {
                check_serde(&field.attrs, Position::Field).is_ok_and(|serde| !serde.skip)
            })
            .map(|field| replace_paths(field, &[name, &field_name(field)]))
            .collect(),
        ast::Style::Unit => Vec::new(),
    }
}

fn invalid_name(name: &str, field: &Field) -> darling::Error {
    darling::Error::custom(format!(
        "{name:?} isn't a valid Terraform attribute name: use lowercase letters, digits and underscores"
    ))
    .with_span(field.ident.as_ref().expect("named fields"))
}

fn field_name(field: &Field) -> String {
    let name = field.ident.as_ref().expect("named fields").to_string();
    name.strip_prefix("r#").unwrap_or(&name).to_owned()
}

/// Terraform only accepts lowercase letters, digits and underscores, starting with a letter or underscore.
fn valid_attribute_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn expand_field(
    field: &Field,
    name: &str,
    checks: &mut Vec<TokenStream>,
) -> darling::Result<Expanded> {
    let ident = field.ident.as_ref().expect("named fields");
    let ty = &field.ty;
    let krate = quote!(::terracrab);
    let proto = quote!(#krate::proto::tfplugin6::schema);
    let error = |message: &str| darling::Error::custom(message).with_span(ident);

    let has_default = field.default.is_some();
    if field.required.is_present() || field.nested.is_present() {
        return Err(error(
            "`required` and `nested` are inferred from the field type; remove the flag",
        ));
    }
    // A default makes the attribute optional for the user and computed for Terraform.
    let optional = field.optional.is_present() || has_default;
    let computed = field.computed.is_present() || has_default;

    if let Some(options) = &field.block {
        let flags = [
            optional,
            computed,
            field.sensitive.is_present(),
            field.write_only.is_present(),
            field.requires_replace.is_present(),
        ];
        if flags.into_iter().any(|flag| flag) {
            return Err(error(
                "blocks take no attribute flags: their presence is decided by `min_items`/`max_items`",
            ));
        }
        let options = options.clone().unwrap_or_default();
        let min_items = options.min_items.unwrap_or_default();
        let max_items = options.max_items.unwrap_or_default();
        return Ok(Expanded::Block(quote! {
            #proto::NestedBlock {
                type_name: ::std::string::String::from(#name),
                block: ::std::option::Option::Some(
                    <<#ty as #krate::schema::BlockNesting>::Item as #krate::schema::TfSchema>::block(),
                ),
                nesting: <#ty as #krate::schema::BlockNesting>::NESTING.into(),
                min_items: #min_items,
                max_items: #max_items,
            }
        }));
    }

    if optional && !computed {
        return Err(error(
            "optionality is inferred from `Option<T>`; `optional` is only used with `computed`",
        ));
    }
    checks.push(no_blocks(ty));
    let optional = if computed {
        checks.push(quote_spanned!(ty.span()=> #krate::schema::assert_attr::<#ty>();));
        quote!(#optional)
    } else {
        quote!(<#ty as #krate::schema::TfType>::OPTIONAL)
    };

    let sensitive = field.sensitive.is_present();
    let write_only = field.write_only.is_present();
    let deprecated = field.deprecated.is_some();
    let deprecation_message = field.deprecated.clone().unwrap_or_default();
    let description = description(&field.attrs);

    Ok(Expanded::Attribute(quote! {
        #proto::Attribute {
            name: ::std::string::String::from(#name),
            description: ::std::string::String::from(#description),
            required: !#computed && !#optional,
            optional: #optional,
            computed: #computed,
            sensitive: #sensitive,
            write_only: #write_only,
            deprecated: #deprecated,
            deprecation_message: ::std::string::String::from(#deprecation_message),
            ..#krate::schema::attribute_type::<#ty>(#name)
        }
    }))
}

/// Doc comments, one line each, with the space after `///` removed.
fn description(attrs: &[Attribute]) -> String {
    let lines: Vec<String> = attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .filter_map(|attr| match &attr.meta {
            syn::Meta::NameValue(syn::MetaNameValue {
                value:
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(doc),
                        ..
                    }),
                ..
            }) => Some(doc.value()),
            _ => None,
        })
        .map(|line| {
            line.strip_prefix(' ')
                .unwrap_or(&line)
                .trim_end()
                .to_owned()
        })
        .collect();
    lines.join("\n").trim().to_owned()
}

/// Reads the serde attributes that affect names, rejecting the ones that would make serde's names differ from the
/// schema's: renames are only supported for enum variants, where Rust's and Terraform's conventions differ.
fn check_serde(attrs: &[Attribute], position: Position) -> darling::Result<Serde> {
    let mut serde = Serde::default();
    let mut errors = darling::Error::accumulator();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        let result = attr.parse_nested_meta(|meta| {
            let path = &meta.path;
            let key = path
                .get_ident()
                .map(ToString::to_string)
                .unwrap_or_default();
            let unsupported = |why: &str| {
                darling::Error::custom(format!(
                    "`serde({key})` isn't supported with TfSchema: {why}"
                ))
                .with_span(path)
            };
            match (key.as_str(), position) {
                ("rename", Position::Variant) => {
                    serde.rename = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                    return Ok(());
                }
                ("rename_all", Position::Enum) => {
                    let rule = meta.value()?.parse::<syn::LitStr>()?;
                    match rule.value().parse::<RenameRule>() {
                        Ok(rule) => serde.rename_all = Some(rule),
                        Err(()) => errors
                            .push(darling::Error::custom("unknown rename rule").with_span(&rule)),
                    }
                    return Ok(());
                }
                ("skip", Position::Field | Position::Variant) => serde.skip = true,
                ("rename" | "rename_all" | "alias" | "flatten", _) => {
                    errors.push(unsupported("attribute names are the field names"));
                }
                ("tag" | "content" | "untagged", Position::Enum) => {
                    errors.push(unsupported(
                        "enums are externally tagged, one optional attribute per variant",
                    ));
                }
                _ => {}
            }
            // Skip any value (`= ...` or `(...)`) of attributes we don't care about.
            if meta.input.peek(syn::Token![=]) {
                meta.value()?.parse::<syn::Expr>()?;
            } else if meta.input.peek(syn::token::Paren) {
                let _ignored: proc_macro2::TokenTree = meta.input.parse()?;
            }
            Ok(())
        });
        if let Err(error) = result {
            errors.push(error.into());
        }
    }
    errors.finish_with(serde)
}
