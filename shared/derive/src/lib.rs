//! Structural traversal only. No user callbacks and no field-level opt-outs.
use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use proc_macro_crate::{crate_name, FoundCrate};
use quote::{format_ident, quote};
use syn::{parse_macro_input, parse_quote, Data, DeriveInput, Fields};

#[proc_macro_derive(Trace, attributes(trace))]
pub fn derive_trace(input: TokenStream) -> TokenStream {
    derive(input, "ygc-shared", false)
}

// Select the ABI in the runtime crate, not with cfg!(feature = ...) in the
// consumer. Cargo may also build a standalone ygc-shared in the same graph.
#[proc_macro_derive(TraceConcurrent, attributes(trace))]
pub fn derive_concurrent(input: TokenStream) -> TokenStream {
    derive(input, "ygc", false)
}

#[proc_macro_derive(TraceLocal, attributes(trace))]
pub fn derive_local(input: TokenStream) -> TokenStream {
    derive(input, "ygc", true)
}

fn derive(input: TokenStream, runtime: &str, local: bool) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(input, runtime, local)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(input: DeriveInput, runtime: &str, local: bool) -> syn::Result<Tokens> {
    let krate = match crate_name(runtime) {
        Ok(FoundCrate::Name(n)) => format_ident!("{}", n),
        _ => format_ident!("{}", runtime.replace('-', "_")),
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
    bounds.make_where_clause().predicates.push(if local {
        parse_quote!(Self: 'static)
    } else {
        parse_quote!(Self: ::#krate::__private::Send + ::#krate::__private::Sync + 'static)
    });
    if !leaf {
        for param in bounds.type_params_mut() {
            param.bounds.push(parse_quote!(::#krate::Trace));
        }
    }
    let (impl_args, _, where_clause) = bounds.split_for_impl();

    let mut by_value = Vec::new();
    let mut types = Vec::new();
    let mut fields_by_arm = Vec::new();
    let mut arm = |path: Tokens, fields: &Fields| -> syn::Result<Tokens> {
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
            if !local && !leaf {
                types.push(field.ty.clone());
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
        by_value.push(quote!(#pattern => { #(let _ = #locals;)* }));
        fields_by_arm.push((pattern.clone(), locals.clone()));
        Ok(quote!(#pattern => { #(#layout::edges(#locals, __ygc_visitor);)* }))
    };
    let arms = match &input.data {
        Data::Struct(s) => vec![arm(quote!(Self), &s.fields)?],
        Data::Enum(e) => e
            .variants
            .iter()
            .map(|v| {
                for attr in &v.attrs {
                    if attr.path().is_ident("trace") {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "variant-level tracing overrides are not supported",
                        ));
                    }
                }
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
        // Use the runtime's Drop re-export for the coherence check. Also
        // require rustc to type-check the same pattern by value. The latter
        // check needs no crate paths: a type with Drop cannot move out a
        // non-Copy field (E0509). Every owned edge has a non-Copy handle.
        // The method is never called and does not install a destructor.
        let guard = quote! {
            const _: () = {
                #[allow(dead_code)]
                trait MustNotHaveCustomDrop {
                    fn check_moves(self) where Self: ::#krate::__private::Sized {}
                }
                #[allow(drop_bounds)]
                impl<T: ::#krate::__private::RustDrop> MustNotHaveCustomDrop for T {}
                impl #original MustNotHaveCustomDrop for #name #args #original_where {
                    fn check_moves(self) where Self: ::#krate::__private::Sized {
                        match self { #(#by_value),* }
                    }
                }
            };
        };
        let body = if arms.is_empty() {
            quote!(match *self {})
        } else {
            quote!(match self { #(#arms),* })
        };
        (guard, body)
    };
    if local {
        let methods = ["trace", "root", "unroot"].map(|op| {
            let method = format_ident!("{}", op);
            let visit = if leaf {
                quote!()
            } else if fields_by_arm.is_empty() {
                quote!(match *self {})
            } else {
                let cases = fields_by_arm.iter().map(|(pattern, locals)| {
                    quote!(#pattern => { #(unsafe { #layout::#method(#locals) };)* })
                });
                quote!(match self { #(#cases),* })
            };
            quote! {
                #[inline]
                unsafe fn #method(&self) { #visit }
            }
        });
        return Ok(quote! {
            #guard
            unsafe impl #impl_args #layout for #name #args #where_clause {
                #(#methods)*
            }
        });
    }
    // The coherence guard rules out a custom destructor on a structural
    // type. Every field of every variant must qualify. Opaque leaves keep
    // the conservative default, including leaves that own Rust resources.
    let drop_check = (!leaf).then(|| {
        quote! {
            const EDGE_DROP_ONLY: bool = true #(&& <#types as #layout>::EDGE_DROP_ONLY)*;
        }
    });
    Ok(quote! {
        #guard
        unsafe impl #impl_args #layout for #name #args #where_clause {
            const HAS_EDGES: bool = !#leaf;
            #drop_check
            #[inline]
            fn edges(&self, __ygc_visitor: &mut ::#krate::__private::Visitor<'_>) {
                #body
            }
        }
    })
}
