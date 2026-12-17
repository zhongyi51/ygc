use proc_macro_crate::{crate_name, FoundCrate};
use quote::{format_ident, quote};
use synstructure::{decl_derive, AddBounds, Structure};

// Resolve Cargo aliases (including gc = { package = "ygc-local", ... }).
// An absolute path also works in this package's examples and integration tests.
fn runtime() -> proc_macro2::TokenStream {
    let name = match crate_name("ygc-local") {
        // proc_macro_crate resolves the package name in integration tests.
        // The library keeps its original [lib] name for 0.1 clients.
        Ok(FoundCrate::Name(name)) if name != "ygc_local" => format_ident!("{}", name),
        _ => format_ident!("ygc"),
    };
    quote!(::#name)
}

decl_derive!([Trace, attributes(unsafe_ignore_trace)] => derive_trace);

fn derive_trace(mut s: Structure<'_>) -> proc_macro2::TokenStream {
    let krate = runtime();
    s.filter(|bi| {
        !bi.ast()
            .attrs
            .iter()
            .any(|attr| attr.path().is_ident("unsafe_ignore_trace"))
    });
    let trace_body = s.each(|bi| quote!(mark(#bi)));
    // Looking at just one of several variants would not prove the property
    // for a whole page. Keep the conservative Trace default for such enums.
    let empty = if s.variants().len() == 1 {
        let checks = s.each(|bi| {
            quote! {
                if !#krate::Trace::__ygc_skip_finalize(#bi) { return false; }
            }
        });
        quote! {
            #[inline] fn __ygc_skip_finalize(&self) -> bool {
                if !#krate::Finalize::__ygc_empty_callback(self) { return false; }
                match *self { #checks }
                true
            }
        }
    } else {
        quote!()
    };

    s.add_bounds(AddBounds::Fields);
    let trace_impl = s.unsafe_bound_impl(
        quote!(#krate::Trace),
        quote! {
            #empty
            #[inline] unsafe fn trace(&self) {
                #[allow(dead_code)]
                #[inline]
                fn mark<T: #krate::Trace + ?Sized>(it: &T) {
                    unsafe { #krate::Trace::trace(it) };
                }
                match *self { #trace_body }
            }
            #[inline] unsafe fn root(&self) {
                #[allow(dead_code)]
                #[inline]
                fn mark<T: #krate::Trace + ?Sized>(it: &T) {
                    unsafe { #krate::Trace::root(it) };
                }
                match *self { #trace_body }
            }
            #[inline] unsafe fn unroot(&self) {
                #[allow(dead_code)]
                #[inline]
                fn mark<T: #krate::Trace + ?Sized>(it: &T) {
                    unsafe { #krate::Trace::unroot(it) };
                }
                match *self { #trace_body }
            }
            #[inline] fn finalize_glue(&self) {
                #krate::Finalize::finalize(self);
                #[allow(dead_code)]
                #[inline]
                fn mark<T: #krate::Trace + ?Sized>(it: &T) {
                    #krate::Trace::finalize_glue(it);
                }
                match *self { #trace_body }
            }
        },
    );

    // We also implement drop to prevent unsafe drop implementations on this
    // type and encourage people to use Finalize. This implementation will
    // call `Finalize::finalize` if it is safe to do so.
    let drop_impl = s.unbound_impl(
        quote!(::std::ops::Drop),
        quote! {
            fn drop(&mut self) {
                if #krate::finalizer_safe() {
                    #krate::Finalize::finalize(self);
                }
            }
        },
    );

    quote! {
        #trace_impl
        #drop_impl
    }
}

decl_derive!([Finalize] => derive_finalize);

#[allow(clippy::needless_pass_by_value)]
fn derive_finalize(s: Structure<'_>) -> proc_macro2::TokenStream {
    let krate = runtime();
    s.unbound_impl(
        quote!(#krate::Finalize),
        quote! {
            #[inline] fn __ygc_empty_callback(&self) -> bool { true }
        },
    )
}
