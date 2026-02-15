mod durable_object;
mod event;
mod rpc;
mod send;

use proc_macro::TokenStream;

/// Integrate the struct with the Workers Runtime as Durable Object.\
/// Requires the `DurableObject` trait with the durable_object attribute macro on the struct.
///
/// ## Example
///
/// ```rust
/// #[durable_object]
/// pub struct Chatroom {
///     users: Vec<User>,
///     messages: Vec<Message>,
///     state: State,
///     env: Env, // access `Env` across requests, use inside `fetch`
/// }
///
/// impl DurableObject for Chatroom {
///     fn new(state: State, env: Env) -> Self {
///         Self {
///             users: vec![],
///             messages: vec![],
///             state,
///             env,
///         }
///     }
///
///     async fn fetch(&self, _req: Request) -> Result<Response> {
///         // do some work when a worker makes a request to this DO
///         Response::ok(&format!("{} active users.", self.users.len()))
///     }
/// }
/// ```
///
/// ## Note
///
/// By default all durable object events are enabled.
/// Arguments may be provided to the macro to only generate the desired events, and reduce the generated JS & Wasm output:
///
/// * `fetch`: simple `fetch` target
/// * `alarm`: with [Alarms API](https://developers.cloudflare.com/durable-objects/examples/alarms-api/)
/// * `websocket`: [WebSocket server](https://developers.cloudflare.com/durable-objects/examples/websocket-hibernation-server/)
///
/// ```rust
/// #[durable_object(fetch)]
/// pub struct Chatroom {
///     users: Vec<User>,
///     messages: Vec<Message>,
///     state: State,
///     env: Env, // access `Env` across requests, use inside `fetch`
/// }
/// ```
#[proc_macro_attribute]
pub fn durable_object(attr: TokenStream, item: TokenStream) -> TokenStream {
    durable_object::expand_macro(attr.into(), item.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// The `event` macro is used to denote a [Worker handler](https://developers.cloudflare.com/workers/runtime-apis/handlers/), essentially binding from
/// the JS runtime to a Rust function.
///
/// As of right now, the following attributes are supported:
/// * `fetch`: [Fetch Handler](https://developers.cloudflare.com/workers/runtime-apis/handlers/fetch/)
/// * `scheduled`: [Scheduled Handler](https://developers.cloudflare.com/workers/runtime-apis/handlers/scheduled/)
/// * `queue`: [Queue Handler](https://developers.cloudflare.com/queues/reference/javascript-apis/#consumer)
///   * This attribute is only available when the `queue` feature is enabled.
/// * `start`: merely creates a [wasm-bindgen start function](https://rustwasm.github.io/wasm-bindgen/reference/attributes/on-rust-exports/start.html)
/// * `respond_with_errors`: if this attribute is present, the function will return a `Response` object with a 500 status code and the status text of the error message, if an error occurs
///
/// The macro is expanded into a different function signature, depending on the attributes used
///
/// # Fetch
///
/// At a high-level, the `fetch` handler is used to handle incoming HTTP requests. The function signature for a `fetch` handler is conceptually something like:
///  
/// ```rust
/// async fn fetch(req: impl From<web_sys::Request>, env: Env, ctx: Context) -> Result<impl Into<web_sys::Response>, impl Into<Box<dyn Error>>>
/// ```
///
/// In other words, it takes some "request" object that can be derived *from* a `web_sys::Request` (into whatever concrete Request type you like),
/// and returns some "response" object that can be converted *into* a `web_sys::Response` (from whatever concrete Response type you like).
/// Error types can be any type that implements [`std::error::Error`].
///
/// In practice, the "request" and "response" objects are usually one of these concrete types, supported out of the box:
///
/// ### worker::{Request, Response}
///
/// ```rust
/// #[event(fetch, respond_with_errors)]
/// async fn main(req: worker::Request, env: Env, ctx: Context) -> Result<worker::Response> {
///   worker::Response::ok("Hello World (worker type)")
/// }
/// ```
///
/// ### web_sys::{Request, Response}
///
/// ```rust
/// #[event(fetch, respond_with_errors)]
/// async fn main(req: web_sys::Request, env: Env, ctx: Context) -> Result<web_sys::Response> {
///   Ok(web_sys::Response::new_with_opt_str(Some("Hello World (native type)".into())).unwrap())
/// }
/// ```
///
/// ### axum (with `http` feature)
///
/// ```rust
///  #[event(fetch)]
/// async fn fetch(req: HttpRequest, env: Env, ctx: Context) -> Result<http::Response<axum::body::Body>> {
///   Ok(router().call(req).await?)
/// }
/// ```
#[proc_macro_attribute]
pub fn event(attr: TokenStream, item: TokenStream) -> TokenStream {
    event::expand_macro(attr, item)
}

#[proc_macro_attribute]
/// Convert an async function which is `!Send` to be `Send`.
///
/// This is useful for implementing async handlers in frameworks which
/// expect the handler to be `Send`, such as `axum`.
///
/// ```rust
/// #[worker::send]
/// async fn foo() {
///     // JsFuture is !Send
///     let fut = JsFuture::from(promise);
///     fut.await
/// }
/// ```
pub fn send(attr: TokenStream, stream: TokenStream) -> TokenStream {
    send::expand_macro(attr, stream)
}

/// Generates RPC client and server bindings.
///
/// This macro simplifies creating type-safe RPCs between Workers, such as for
/// communicating with a Durable Object. It can be applied to either a `trait`
/// definition or an inherent `impl` block.
///
/// # On a `trait`
///
/// When applied to a trait, it generates a client struct named `{TraitName}Service`
/// that implements the trait. This is useful for defining a shared RPC interface
/// that both the client and server can depend on.
///
/// ```rust
/// use worker::*;
///
/// #[rpc]
/// pub trait Calculator {
///     async fn add(&self, a: i32, b: i32) -> Result<i32>;
/// }
///
/// async fn usage(stub: Stub) -> Result<()> {
///     // The generated client can be created from a `Stub` or `Fetcher`.
///     let client: CalculatorService = stub.into();
///
///     let sum = client.add(5, 10).await?;
///     assert_eq!(sum, 15);
///
///     Ok(())
/// }
/// ```
///
/// # On an `impl` block
///
/// When applied to an inherent `impl` block (e.g., `impl MyType`), it automatically
/// creates an RPC interface from the public async methods. This is convenient for
/// exposing methods on a Durable Object without defining a separate `trait`.
///
/// The macro generates:
/// 1. A new `pub` trait named `{TypeName}Rpc` based on the public methods.
/// 2. A `pub` client struct named `{TypeName}Service`.
/// 3. The necessary `wasm-bindgen` attributes on the original `impl` block to make it callable.
///
/// ```rust
/// use worker::*;
///
/// #[durable_object]
/// pub struct Counter {
///     value: i32,
///     state: State,
/// }
///
/// #[rpc]
/// impl Counter {
///     // This public async method will be part of the RPC interface.
///     pub async fn increment(&mut self, amount: i32) -> Result<i32> {
///         self.value += amount;
///         Ok(self.value)
///     }
///
///     // Non-public methods are ignored.
///     fn get_internal_value(&self) -> i32 {
///         self.value
///     }
/// }
///
/// impl DurableObject for Counter {
///     fn new(state: State, _env: Env) -> Self {
///         Self { value: 0, state }
///     }
///
///     async fn fetch(&self, _req: Request) -> Result<Response> {
///         // The RPC methods are automatically handled.
///         // The `fetch` handler is only needed for non-RPC HTTP requests.
///         Response::ok(&format!("current value: {}", self.value))
///     }
/// }
///
/// async fn usage(stub: Stub) -> Result<()> {
///     // Use the generated client struct.
///     let mut client: CounterService = stub.into();
///
///     let new_value = client.increment(5).await?;
///     assert_eq!(new_value, 5);
///
///     Ok(())
/// }
/// ```
///
/// # Method Requirements
///
/// For a method to be included in the RPC interface, it must meet the following criteria:
/// - It must be `async`.
/// - It must have a receiver (`&self` or `&mut self`).
/// - It must return a `worker::Result<T>`.
/// - Its arguments must be simple identifiers (e.g., `name: String`), not patterns.
/// - The type `T` in `worker::Result<T>` and all argument types must implement `serde::Serialize` and `serde::Deserialize` for data transfer.
/// - As a special case, if an argument or the success type `T` in `worker::Result<T>` is `wasm_bindgen::JsValue`, it will be passed through directly without serialization. This is useful for performance-critical paths or for handling types that cannot be serialized.
#[proc_macro_attribute]
pub fn rpc(attr: TokenStream, item: TokenStream) -> TokenStream {
    rpc::expand_macro(attr, item)
}

#[doc(hidden)]
#[proc_macro_attribute]
pub fn consume(_: TokenStream, _: TokenStream) -> TokenStream {
    TokenStream::new()
}
