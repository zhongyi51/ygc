//! Structural traversal only. No user callbacks and no field-level opt-outs.
use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use proc_macro_crate::{crate_name, FoundCrate};
use quote::{format_ident, quote};
use syn::{parse_macro_input, parse_quote, Data, DeriveInput, Fields};

#[proc_macro_derive(Trace, attributes(trace))]
pub fn derive_trace(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(input: DeriveInput) -> syn::Result<Tokens> {
    let krate = match crate_name("ygc-shared") {
        Ok(FoundCrate::Name(n)) => format_ident!("{}", n),
        _ => format_ident!("ygc_shared"),
    };
    let layout = quote!(::#krate::__private::Layout);
    let name = input.ident;
    let mut leaf = false;
    for attr in &input.attrs {
        if attr.path().is_ident("trace") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("leaf") && !leaf {
                    leaf = true;
                    Ok(())
                } else {
                    Err(meta.error("only #[trace(leaf)] on the whole type is supported"))
                }
            })?;
        }
    }
    let (original, args, original_where) = input.generics.split_for_impl();
    let mut bounds = input.generics.clone();
    bounds.make_where_clause().predicates.push(parse_quote!(
        Self: ::core::marker::Send + ::core::marker::Sync + 'static
    ));
    if !leaf {
        for param in bounds.type_params_mut() {
            param.bounds.push(parse_quote!(::#krate::Trace));
        }
    }
    let (impl_args, _, where_clause) = bounds.split_for_impl();

    let arm = |path: Tokens, fields: &Fields| -> syn::Result<Tokens> {
        let mut names = Vec::new();
        let mut locals = Vec::new();
        for (i, field) in fields.iter().enumerate() {
            for attr in &field.attrs {
                if attr.path().is_ident("trace") {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "field-level tracing overrides are not supported",
                    ));
                }
            }
            locals.push(format_ident!("__ygc_field_{i}"));
            if let Some(id) = &field.ident {
                names.push(id);
            }
        }
        let pattern = match fields {
            Fields::Unit => path,
            Fields::Unnamed(_) => quote!(#path( #(#locals),* )),
            Fields::Named(_) => quote!(#path { #(#names: #locals),* }),
        };
        Ok(quote!(#pattern => { #(#layout::edges(#locals, __ygc_visitor);)* }))
    };
    let arms = match &input.data {
        Data::Struct(s) => vec![arm(quote!(Self), &s.fields)?],
        Data::Enum(e) => e
            .variants
            .iter()
            .map(|v| {
                let id = &v.ident;
                arm(quote!(Self::#id), &v.fields)
            })
            .collect::<syn::Result<Vec<_>>>()?,
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                name,
                "Trace does not support unions",
            ))
        }
    };
    let (guard, body) = if leaf {
        // An opaque value can have ordinary Drop. Any Gc it owns is then
        // counted as an outside reference, never subtracted as an edge.
        (quote!(), quote!())
    } else {
        // Coherence prevents both our structural walk and a custom destructor
        // from having access to a dying set of edges. Unlike an empty Drop
        // impl this permits Rust's normal moves out of standalone structs.
        let guard = quote! {
            const _: () = {
                trait MustNotHaveCustomDrop {}
                #[allow(drop_bounds)]
                impl<T: ::core::ops::Drop> MustNotHaveCustomDrop for T {}
                impl #original MustNotHaveCustomDrop for #name #args #original_where {}
            };
        };
        let body = if arms.is_empty() {
            quote!(match *self {})
        } else {
            quote!(match self { #(#arms),* })
        };
        (guard, body)
    };
    Ok(quote! {
        #guard
        unsafe impl #impl_args #layout for #name #args #where_clause {
            const HAS_EDGES: bool = !#leaf;
            #[inline]
            fn edges(&self, __ygc_visitor: &mut ::#krate::__private::Visitor<'_>) {
                #body
            }
        }
    })
}
