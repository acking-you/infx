# Providers and authentication

INFX uses fx's provider layer. Bring your own key for any OpenAI
Responses-compatible endpoint, or sign in to Codex or Grok. Credentials are
saved in the harness's profile, and SDK and ACP callers share the same login
jobs.

```rust,no_run
async fn sign_in(harness: infx::Harness) -> infx::Result<()> {
    use infx::Provider;

    // Validate, persist, and activate a BYOK URL/key pair.
    harness.configure_provider("https://your-provider.example/v1", "your-key").await?;

    // Both Codex and Grok default to device-code authorization.
    let login = harness.login(Provider::Codex).await?;
    println!("Open {} and enter {}", login["verificationUri"], login["userCode"]);

    // The user can authorize from a browser on another device.
    let status = harness.login_status().await?;
    if status["state"] == "succeeded" {
        harness.switch_provider(Provider::Codex).await?;
    }
    Ok(())
}
```

## Bring your own key

Pass the endpoint and key to the builder with `base_url` and `api_key`, or to
`infx run` with `--base-url` and `--api-key-env`. `configure_provider`
validates, persists, and activates a pair at runtime.

BYOK currently uses the OpenAI Responses protocol. An endpoint that implements
only Chat Completions is not sufficient. Select a model actually offered by
your provider.

The base URL must use `https`, or `http` for `localhost`, `127.0.0.1`, or
`[::1]`, and hold no user name, query, or fragment. `build` and
`configure_provider` refuse any other URL and say which rule it broke, for
example `InsecureBaseUrl: base_url uses https, or http only for localhost,
127.0.0.1, or [::1]`. fx never sends the key to another endpoint instead.

Configured BYOK credentials survive temporary provider switches. A pair saved
by `configure_provider` also wins over the builder's `api_key` and `base_url`
on later runs with the same state directory, until `logout(Provider::Gateway)`
removes it.

## Device-code sign-in

Device authorization works on remote hosts without a local browser or callback
listener. `login` waits for the initial device-code request, then returns a
snapshot containing `verificationUri`, `userCode`, `authorizationUrl` (which may
include the code), and `expiresIn` seconds. Check `state` for a preparation
failure before displaying these fields. The native runtime polls for approval,
validates the account, and saves credentials in the instance profile.

ACP `fx/provider/login/start` also defaults to `"method":"device_code"`. It
returns immediately, possibly with `"state":"preparing"`; poll
`fx/provider/login/status` to obtain the code and observe completion. SDK and
ACP callers share the same login job, including cancellation. The private
device credential is never part of these snapshots. Final status remains
observable after completion.

## Browser sign-in

To use a browser callback explicitly, call
`login_with_method(provider, infx::LoginMethod::Browser)` or pass
`"method":"browser"` over ACP. Grok's browser flow additionally accepts a
manual callback code when `acceptsManualCode` is true. This is separate from
entering a device code on the provider website. The application controls
browser opening and display; the library never takes over its UI.

## Subscriptions from the CLI

After a sign-in saved in a state directory, `infx run` and `infx acp` use the
subscription with `--provider codex` or `--provider grok` and the same
`--state-dir`. `--model` is optional there: without it the CLI starts the
engine on the default provider and then switches, as `switch_provider` does.
fx then picks a model from the provider's model list, the one saved for that
provider in the state directory if there is one. That switch needs the saved
sign-in and the provider's model list, so the CLI fails at the start without
them.

Through the SDK, select a subscription the same way: build the harness, then
call `switch_provider`. A builder given `Provider::Codex` or `Provider::Grok`
starts only with a model, from `Builder::model` or saved for that provider in
the state directory.

## Other controls

Other controls include `cancel_login`, `submit_login_code`, `provider_status`,
`provider_usage`, `refresh_credentials`, and `logout`. Refresh activates the
refreshed subscription provider. Logout removes its persisted credentials and
clears the active binding when applicable.

`import_cli_credentials` and `credential_import_status` expose fx's existing
Codex/Grok CLI import flow. Imports use the instance profile and explicit
environment entries, rather than silently reading the application's default
credential directories.

The [device authorization example](../crates/infx/examples/oauth.rs) and the
[provider control example](../crates/infx/examples/provider.rs) run these
flows end to end.
