use heck::ToSnakeCase;
use proc_macro::TokenStream;
use proc_macro2::Ident;
use quote::{format_ident, quote, ToTokens};
use syn::{
    parse_macro_input, parse_quote, FnArg, GenericArgument, ImplItem, ImplItemFn, Item, ItemImpl,
    ItemTrait, Pat, PatType, PathArguments, Result, ReturnType, TraitItem, Type, Visibility,
};

pub fn expand_macro(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let parsed_item: Item = parse_macro_input!(item as Item);

    let result: proc_macro2::TokenStream = match expand_macro_inner(parsed_item) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    };

    TokenStream::from(result)
}

fn expand_macro_inner(parsed_item: Item) -> Result<proc_macro2::TokenStream> {
    match parsed_item {
        Item::Impl(impl_item) => expand_from_impl(impl_item),
        Item::Trait(trait_item) => expand_from_trait(trait_item, false),
        _ => Err(syn::Error::new_spanned(
            parsed_item,
            "the `rpc` macro can only be applied to trait or impl blocks.",
        )),
    }
}

fn expand_from_impl(mut impl_item: ItemImpl) -> Result<proc_macro2::TokenStream> {
    if impl_item.trait_.is_some() {
        return Err(syn::Error::new_spanned(
            impl_item,
            "when applying `rpc` to an impl block, it must be an inherent impl (e.g., `impl MyStruct { ... }`), not a trait implementation.",
        ));
    }

    let struct_ident = get_self_ty_ident(&impl_item.self_ty)?;

    let trait_methods = impl_item
        .items
        .iter()
        .filter_map(|item| match item {
            ImplItem::Fn(method) => Some(method),
            _ => None,
        })
        .filter(|method| matches!(method.vis, Visibility::Public(_)))
        .map(extract_trait_method_from_impl)
        .collect::<Result<Vec<_>>>()?;

    let trait_name = format_ident!("{}Rpc", struct_ident);
    let generics = &impl_item.generics;
    let where_clause = &generics.where_clause;

    let rpc_trait: ItemTrait = parse_quote! {
        #[doc(hidden)]
        pub trait #trait_name #generics #where_clause {
            #(#trait_methods)*
        }
    };

    for item in &mut impl_item.items {
        if let ImplItem::Fn(method) = item {
            if !matches!(method.vis, Visibility::Public(_)) || method.sig.asyncness.is_none() {
                continue;
            }

            let inner_ty = match parse_return_type(&method.sig.output) {
                Ok(ty) => ty,
                Err(_) => continue,
            };

            method
                .attrs
                .push(parse_quote! { #[::wasm_bindgen::prelude::wasm_bindgen(catch, wasm_bindgen = ::worker::wasm_bindgen)] });

            if !is_js_value(inner_ty) {
                let original_block = &method.block;
                method.block = parse_quote! {
                    {
                        let result = async #original_block.await;
                        result.and_then(|ok_value| {
                            ::worker::serde_wasm_bindgen::to_value(&ok_value)
                                .map_err(::worker::Error::from)
                        })
                    }
                };
                method.sig.output =
                    parse_quote! { -> ::worker::Result<::worker::wasm_bindgen::JsValue> };
            }
        }
    }

    let expanded_impl = wasm_bindgen_macro_support::expand(
        quote! { wasm_bindgen = ::worker::wasm_bindgen },
        impl_item.to_token_stream(),
    )
    .expect("wasm_bindgen macro failed to expand");

    let expanded_trait = expand_from_trait(rpc_trait, true)?;

    Ok(quote! {
        #expanded_trait
        #expanded_impl
    })
}

fn get_self_ty_ident(self_ty: &Type) -> Result<&Ident> {
    match self_ty {
        Type::Path(type_path) => type_path
            .path
            .get_ident()
            .ok_or_else(|| {
                syn::Error::new_spanned(
                    self_ty,
                    "the impl block must be on a simple type without generics, e.g., `MyStruct`.",
                )
            }),
        _ => {
            Err(syn::Error::new_spanned(self_ty, "the `rpc` macro can only be applied to impl blocks on structs or enums with a simple identifier."))
        }
    }
}

fn extract_trait_method_from_impl(method: &ImplItemFn) -> Result<proc_macro2::TokenStream> {
    let trait_method_sig = &method.sig;

    if trait_method_sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            trait_method_sig,
            "RPC method must be async.",
        ));
    }

    match trait_method_sig.inputs.first() {
        Some(FnArg::Receiver(r)) => {
            if r.reference.is_none() {
                return Err(syn::Error::new_spanned(
                    r,
                    "the receiver of an RPC method must be a reference (`&self` or `&mut self`).",
                ));
            }
        }
        _ => {
            return Err(syn::Error::new_spanned(
                trait_method_sig,
                "RPC methods must have a receiver (`&self` or `&mut self`).",
            ));
        }
    }

    Ok(quote! { #trait_method_sig; })
}

fn expand_from_trait(
    trait_item: ItemTrait,
    strip_rpc_suffix: bool,
) -> Result<proc_macro2::TokenStream> {
    let trait_ident = &trait_item.ident;
    let base_name = if strip_rpc_suffix {
        trait_ident
            .to_string()
            .strip_suffix("Rpc")
            .expect("trait name should end with 'Rpc' when generated from an impl block")
            .to_string()
    } else {
        trait_ident.to_string()
    };

    let client_struct_ident = format_ident!("{}Service", base_name);
    let sys_struct_ident = format_ident!("{}Sys", base_name);
    let sys_mod_ident = format_ident!("__{}_rpc_sys", base_name.to_snake_case());

    let mut client_impl_methods = Vec::new();
    let mut sys_methods = Vec::new();

    for item in &trait_item.items {
        if let TraitItem::Fn(method) = item {
            let method_sig = &method.sig;
            let method_ident = &method_sig.ident;

            if method_sig.asyncness.is_none() {
                return Err(syn::Error::new_spanned(
                    method_ident,
                    "RPC method must be async.",
                ));
            }

            let receiver = match method_sig.inputs.first() {
                Some(rec @ FnArg::Receiver(r)) => {
                    if r.reference.is_none() {
                        return Err(syn::Error::new_spanned(
                            method_ident,
                            "the receiver of an RPC method must be a reference (`&self` or `&mut self`).",
                        ));
                    }
                    rec
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        method_ident,
                        "RPC methods must have a receiver (`&self` or `&mut self`).",
                    ));
                }
            };

            let mut args_pat = Vec::new();
            let mut args_ty = Vec::new();
            let mut args_serde = Vec::new();

            for input in method_sig.inputs.iter().skip(1) {
                if let FnArg::Typed(PatType { pat, ty, .. }) = input {
                    if let Pat::Ident(pat_ident) = &**pat {
                        let pat_ident_ident = &pat_ident.ident;
                        args_pat.push(pat_ident_ident);
                        args_ty.push(ty);

                        if is_js_value(ty) {
                            args_serde.push(quote! { #pat_ident_ident.clone() });
                        } else {
                            args_serde.push(quote! {
                                ::worker::serde_wasm_bindgen::to_value(&#pat_ident_ident).map_err(::worker::Error::from)?
                            });
                        }
                    } else {
                        return Err(syn::Error::new_spanned(
                            pat,
                            "RPC method arguments must be simple identifiers (e.g., `arg: u32`); patterns are not supported (e.g., `(a, b): (u32, u32)`).",
                        ));
                    }
                }
            }

            let ret_ty = parse_return_type(&method_sig.output)?;
            let js_name = method_ident.to_string();

            sys_methods.push(quote! {
                #[wasm_bindgen(method, catch, js_name = #js_name, wasm_bindgen = ::worker::wasm_bindgen)]
                pub fn #method_ident(this: &#sys_struct_ident, #(#args_pat: ::worker::wasm_bindgen::JsValue),*) -> ::worker::Result<::worker::js_sys::Promise>;
            });

            let from_value_logic = if is_js_value(ret_ty) {
                quote! { Ok(value) }
            } else {
                quote! { ::worker::serde_wasm_bindgen::from_value(value).map_err(::worker::Error::from) }
            };

            client_impl_methods.push(quote! {
                async fn #method_ident(#receiver, #(#args_pat: #args_ty),*) -> ::worker::Result<#ret_ty> {
                    let promise = self.0.#method_ident(#(#args_serde),*)?;
                    let future = ::worker::wasm_bindgen_futures::JsFuture::from(promise);
                    let value = future.await?;
                    #from_value_logic
                }
            });
        }
    }

    let expanded = quote! {
        #[::worker::async_trait::async_trait(?Send)]
        #trait_item

        #[doc(hidden)]
        mod #sys_mod_ident {
            use super::*;
            use ::worker::wasm_bindgen::prelude::*;
            use ::worker::send::SendWrapper;

            #[wasm_bindgen(wasm_bindgen = ::worker::wasm_bindgen)]
            extern "C" {
                #[wasm_bindgen(extends = ::worker::js_sys::Object, wasm_bindgen = ::worker::wasm_bindgen)]
                #[derive(Debug, Clone)]
                pub type #sys_struct_ident;

                #(#sys_methods)*
            }

            #[doc = "A type-safe RPC client for the `"]
            #[doc = stringify!(#trait_ident)]
            #[doc = "` trait."]
            #[derive(Debug, Clone)]
            pub struct #client_struct_ident(SendWrapper<#sys_struct_ident>);

            impl From<::worker::Fetcher> for #client_struct_ident {
                fn from(fetcher: ::worker::Fetcher) -> Self {
                    Self(SendWrapper::new(fetcher.into_rpc()))
                }
            }

            impl From<::worker::Stub> for #client_struct_ident {
                fn from(stub: ::worker::Stub) -> Self {
                    Self(SendWrapper::new(stub.into_rpc()))
                }
            }

            #[::worker::async_trait::async_trait(?Send)]
            impl #trait_ident for #client_struct_ident {
                #(#client_impl_methods)*
            }
        }

        pub use #sys_mod_ident::#client_struct_ident;
    };

    Ok(expanded)
}

fn is_js_value(ty: &Type) -> bool {
    if let Type::Path(type_path) = ty {
        type_path
            .path
            .segments
            .last()
            .map_or(false, |s| s.ident == "JsValue")
    } else {
        false
    }
}

fn parse_return_type(output: &ReturnType) -> Result<&Type> {
    let ty = match output {
        ReturnType::Type(_, ty) => ty,
        _ => {
            return Err(syn::Error::new_spanned(
                output,
                "RPC methods must return a `worker::Result<T>`.",
            ));
        }
    };

    let type_path = if let Type::Path(type_path) = &**ty {
        type_path
    } else {
        return Err(syn::Error::new_spanned(
            ty,
            "the return type of an RPC method must be a path, such as `worker::Result<T>`.",
        ));
    };

    let segment = if let Some(segment) = type_path.path.segments.last() {
        segment
    } else {
        return Err(syn::Error::new_spanned(
            ty,
            "the return type path is empty; please use `worker::Result<T>`.",
        ));
    };

    if segment.ident != "Result" {
        return Err(syn::Error::new_spanned(
            segment,
            "RPC methods must return a `worker::Result<T>` because network calls can fail.",
        ));
    }

    if let PathArguments::AngleBracketed(args) = &segment.arguments {
        if let Some(GenericArgument::Type(inner_ty)) = args.args.first() {
            Ok(inner_ty)
        } else {
            Err(syn::Error::new_spanned(
                &segment.arguments,
                "the `worker::Result<T>` type must specify its success variant, e.g., `worker::Result<String>`.",
            ))
        }
    } else {
        Err(syn::Error::new_spanned(
            &segment.arguments,
            "the success type for `worker::Result<T>` must be specified using angle brackets, e.g., `worker::Result<String>`.",
        ))
    }
}
