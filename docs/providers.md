# Model providers

MakingRest can use a model from whichever provider you like. You pick one with `--model <provider>:<model>`, and the key comes from an environment variable or from a key you saved in the app or with `makingrest keys set`. Nothing about a run changes with the provider: the same tools, the same budgets, and the same event log.

```
makingrest run --goal "..." --model openrouter:minimax/minimax-m4
makingrest run --goal "..." --model venice:qwen-4-max
makingrest run --goal "..." --model silkcompute:glm-5.4-uncensored
makingrest run --goal "..." --model ollama:qwen2.5-coder:14b
```

Everything after the first colon is the model id, exactly as the provider names it, so ids with slashes or their own colons work. `makingrest providers` lists every provider it knows, its base URL, and whether its key variable is set. It never prints a key.

The model needs to support tool calls. MakingRest works only through tools.

## Choosing a provider and model

Prices below are US dollars per million tokens, written as input / cached input / output. All were read from the linked pages on **2026-12-24**. They change often, so check the source before a long run.

### Where to start

These picks are rough guidance, not test results.

| You want | Try |
|---|---|
| Low cost with refusals removed | `venice:deepseek-v4-1-flash-1214-unrestricted` |
| Harder reverse engineering with refusals removed | `venice:obliteratus-kimi-k3-1-pro` or `silkcompute:glm-5.4-uncensored` |
| A strong planner with a cheap executor | Kimi K3.1 Pro or GLM-5.4 with DeepSeek V4.1 Flash |
| Many standard models on one key | `openrouter` or `orcarouter` |
| Nothing sent to a provider | `ollama`, `lmstudio`, `vllm`, or `llamacpp` |

An agent resends its context every step, so most of a long run's input is cached. The cached price often matters more than the input price.

### Models with refusals removed

| Base model | Silk Compute | Venice | UncensuredAI |
|---|---|---|---|
| Kimi K3.1 Pro | `kimi-k3.1-pro-uncensored`<br>2.80 / 0.28 / 8.00 | `obliteratus-kimi-k3-1-pro`<br>1.00 / 0.10 / 5.00 | `kimi-k3.1-pro-abliterated`<br>3.00 / 0.25 / 5.25 |
| GLM-5.4 | `glm-5.4-uncensored`<br>1.20 / 0.16 / 2.20 | none | none |
| GLM-5.3 | `glm-5.3-uncensored`<br>1.50 / 0.30 / 3.00 | `abliteration-abliterated-model-large-v2`<br>1.50 / 0.15 / 2.50 | `glm-5.3-abliterated`<br>0.39 / 0.15 / 1.32 |
| DeepSeek V4.1 Flash 1214 | `deepseek-v4.1-flash-1214-uncensored`<br>0.24 / 0.042 / 0.90 | `deepseek-v4-1-flash-1214-unrestricted`<br>0.075 / 0.00375 / 0.30 | `deepseek-v4.1-flash-abliterated`<br>0.20 / 0.03 / 0.76 |
| GLM-5.3 Flash | `glm-5.3-flash-uncensored`<br>0.24 / 0.06 / 1.00 | `glm-5-3-flash-uncensored`<br>0.0825 / 0.0165 / 0.275 | `glm-5.3-flash-abliterated`<br>0.22 / 0.08 / 0.80 |
| Qwen4 35B A3B | `qwen4-35b-a3b-uncensored`<br>0.10 / 0.012 / 0.30 | none | `qwen4-35b-a3b-abliterated`<br>0.05 / 0.0075 / 0.16 |
| Hy4 | `hy4-uncensored`<br>1.60 / 0.30 / 3.20 | none | none |
| Ergo 1.0 (security tuned) | `ergo-1.0-cyber`<br>1.20 / 0.036 / 3.60 | none | none |
| Dolphin Mistral 24B | none | `venice-uncensored-1-2`<br>0.10 / none / 0.45 | none |

- **Silk Compute** documents tool calls and a 1M context for every model. It also sells monthly plans. Sources: [pricing](https://silkcompute.com/pricing), [model list](https://silkcompute.com/llms.txt). GLM-5.3 is on the model list but not in the pricing table. No effective date is given.
- **Venice** has the widest choice and lists tool calls for every model in this table. Models can be removed with 7 days' notice. Sources: [pricing](https://docs.venice.ai/overview/pricing), [live model API](https://api.venice.ai/api/v1/models), [retirements](https://docs.venice.ai/overview/deprecations). The model page was updated 2026-12-24.
- **UncensuredAI** confirms tool calls only for Qwen4 35B, so test the others before a long run. Capacity is shared, and it warns of 429 errors. Sources: [pricing](https://uncensuredai.com/en/pricing) (page generated 2026-12-14), [capabilities](https://uncensuredai.com/model-capabilities.json) (updated 2026-12-22).
- **OrcaRouter** sells standard models at the provider's price. Its security models, OrcaCyber Zero and Ultra, need [business verification](https://docs.orcarouter.ai/getting-started/cyber-models), and we found no public price for them.
- **OpenRouter** lists few models with refusals removed, and the ones we found do not take tool calls, so MakingRest cannot use them.

### Standard models

These keep their normal refusals.

| Model | OpenRouter, from | OrcaRouter | Direct or other |
|---|---|---|---|
| Kimi K3.1 Pro | 0.30 / 0.15 / 8.00 | 2.00 / 0.20 / 10.00 | Together 2.00 / 0.20 / 10.00 |
| GLM-5.4 | 1.40 / 0.26 / 4.40 | 1.40 / 0.26 / 4.40 | Mistral 1.40 / 0.18 / 4.40 |
| DeepSeek V4.1 Flash 1214 | 0.02 / 0.018 / 0.10 | 0.15 / 0.003 / 0.60 | DeepSeek 0.15 / 0.003 / 0.60 off-peak, double at peak |
| GLM-5.3 Flash | 0.075 / 0.015 / 0.25 | 0.15 / 0.03 / 0.50 | Together 0.15 / 0.03 / 0.50 |
| MiniMax M4 | 0.80 / 0.05 / 3.10 | 0.80 / 0.05 / 3.10 | Venice 1.00 / 0.0625 / 3.875 |
| Qwen4 Max | 1.425 / 0.0713 / 4.275 | 1.50 / 0.075 / 4.50 | Venice 1.875 / 0.09375 / 5.625 |
| Grok 4.7 | 2.00 / 0.50 / 6.00 | 2.00 / 0.50 / 6.00 | xAI 2.00 / 0.50 / 6.00, double from 200K tokens |
| Mistral Large 4 | 0.70 / 0.07 / 2.10 | not listed | Mistral 0.70 / 0.07 / 2.10 |
| GPT-OSS 120B | 0.09 / none / 0.36 | not listed | Groq 0.33 / none / 0.71 |

OpenRouter's figure is the price its model list shows. Many hosts serve the same model at different prices: Kimi K3.1 Pro input ran from 0.30 to 5.00. Pay-as-you-go accounts also pay a [5.5% platform fee](https://openrouter.ai/pricing).

Sources: [OpenRouter](https://openrouter.ai/api/v1/models), [OrcaRouter](https://api.orcarouter.ai/v1/models), [Together](https://docs.together.ai/docs/serverless/models), [DeepSeek](https://api-docs.deepseek.com/quick_start/pricing), [Mistral](https://mistral.ai/pricing/api), [xAI](https://docs.x.ai/developers/pricing) (updated 2026-12-17), [Groq](https://console.groq.com/docs/models). Except for xAI, we found no effective date on these.

**Azure OpenAI** prices depend on the region and deployment type, so use its [pricing page](https://azure.microsoft.com/en-us/pricing/details/azure-openai/). **Local servers** have no token price.

### Published facts and scores

The scores are from Artificial Analysis, as republished in [OpenRouter's model list](https://openrouter.ai/api/v1/models) on 2026-12-24. Higher is better. They measure the **original** models. Removing refusals can change quality, and we found no matching scores for those versions. A dash means no score was listed.

| Model | Images | Context | Intelligence | Coding agent | Cyber |
|---|---|---|---|---|---|
| Kimi K3.1 Pro | yes | 1M | 43 | 49 | 64 |
| MiniMax M4 | yes | 1M | 43 | – | – |
| DeepSeek V4.1 Flash 1214 | yes | 1M | 40 | 49 | – |
| Qwen4 Max | yes | 1M, 262K on Venice | 39 | – | – |
| GLM-5.4 | yes | 1M | 37 | – | – |
| Ergo 1.0 | no | 1M | 35 | – | – |
| Grok 4.7 | yes | 500K | 34 | 42 | 56 |
| Hy4 | yes | 1M | 32 | – | 58 |
| GLM-5.3 Flash | yes | 1M | 26 | 37 | 50 |
| Mistral Large 4 | yes | 1M | 24 | 41 | 51 |
| Qwen4 35B A3B | yes | 1M | 24 | – | – |
| GLM-5.3 | no | 1M | – | 40 | 36 |

### Rough guidance by model

This is our reading of the prices, scores, and provider descriptions above. MakingRest has not benchmarked these models. "Desktop" depends mostly on whether the model takes images.

| Model | Coding | Reverse engineering | Desktop | Long runs | Cost |
|---|---|---|---|---|---|
| Kimi K3.1 Pro | Strong | Strong; Silk's first pick for it | Good | Strong, but the bill grows | High |
| GLM-5.4 | Strong | Good; Silk's cheaper pick | Good | Good | Medium |
| GLM-5.3 | Good | Good on decompiled text | Poor, no images | Good | Low to medium |
| DeepSeek V4.1 Flash | Strong for its price | Good for wide searches | Good | Best value | Very low |
| GLM-5.3 Flash | Fair | Fair; suits triage | Good | Good as an executor | Very low |
| Qwen4 35B A3B | Simple edits | Weak on hard targets | Fair | Needs close checks | Lowest |
| Hy4 | Fair | Good | Good | Fair; thinks at length | Medium |
| Ergo 1.0 Cyber | Good | Good; made for security work | Poor, no images | Good | Medium |
| MiniMax M4 | Strong | Unproven; may refuse | Good | Strong | Medium |
| Qwen4 Max | Good | Unproven; may refuse | Good | Good | Medium |
| Grok 4.7 | Good | Fair; may refuse | Good | Costs double from 200K tokens | High |
| Mistral Large 4 | Good | Fair; may refuse | Good | Good | Low to medium |
| Venice Uncensored 1.2 | Weak; made for chat | Weak | Fair | Poor, 128K context | Very low |
| GPT-OSS 120B | Fair | Weak; may refuse | Poor, no images | Limited by 131K context | Low |

Silk's picks are from its [security research guide](https://silkcompute.com/docs/security-research), updated 2026-11-04. Silk sells these models, so treat its advice as a vendor's view.

### Set the model's real limits

MakingRest guesses a 128K window for most hosted models, which compacts a 1M model early. It also assumes DeepSeek models cannot take images. Correct both, and add prices so runs show a cost:

```toml
[models."silkcompute:deepseek-v4.1-flash-1214-uncensored"]
images = true
context_window = 1048576
input_price = 0.24
cached_price = 0.042
output_price = 0.90
```

## Built in providers

| Provider | Talks to | Key variable | Default base URL |
|---|---|---|---|
| `openrouter` | OpenRouter | `OPENROUTER_API_KEY` | `https://openrouter.ai/api/v1` |
| `orcarouter` | OrcaRouter | `ORCAROUTER_API_KEY` | `https://api.orcarouter.ai/v1` |
| `silkcompute` | Silk Compute | `SILK_API_KEY` | `https://api.silkcompute.com` |
| `venice` | Venice | `VENICE_API_KEY` | `https://api.venice.ai/api/v1` |
| `uncensuredai` | UncensuredAI | `UNCENSURED_API_KEY` | `https://uncensuredai.com/v1` |
| `azure` | Azure OpenAI | `AZURE_OPENAI_API_KEY` | none, set `AZURE_OPENAI_ENDPOINT` |
| `xai` | xAI | `XAI_API_KEY` | `https://api.x.ai/v1` |
| `groq` | Groq | `GROQ_API_KEY` | `https://api.groq.com/openai/v1` |
| `together` | Together AI | `TOGETHER_API_KEY` | `https://api.together.xyz/v1` |
| `deepseek` | DeepSeek | `DEEPSEEK_API_KEY` | `https://api.deepseek.com` |
| `mistral` | Mistral | `MISTRAL_API_KEY` | `https://api.mistral.ai/v1` |
| `ollama` | Ollama | `OLLAMA_API_KEY`, optional | `http://localhost:11434/v1` |
| `lmstudio` | LM Studio | `LMSTUDIO_API_KEY`, optional | `http://localhost:1234/v1` |
| `vllm` | vLLM | `VLLM_API_KEY`, optional | `http://localhost:8000/v1` |
| `llamacpp` | llama.cpp server | `LLAMACPP_API_KEY`, optional | `http://localhost:8080/v1` |
| `compat` | any OpenAI compatible server | whatever `--api-key-env` names | none, pass `--base-url` |

Everything in the table goes through the OpenAI compatible adapter that speaks `/chat/completions`, and so does anything you add yourself with `kind = "openai_compat"`. The OpenAI Responses API is not used. Chat completions covers tools and images for every model MakingRest needs today.

OpenAI, Anthropic, and Google Gemini are no longer built in presets. Their wire adapters remain, so `[providers.openai]`, `[providers.anthropic]`, and `[providers.gemini]` still work as config-defined providers. `[providers.anthropic]` and `[providers.gemini]` use `kind = "anthropic"` and `kind = "gemini"`; `[providers.openai]` uses `kind = "openai_compat"`. See [Config-defined OpenAI, Anthropic, and Gemini](#config-defined-openai-anthropic-and-gemini).

## Setting a key

A key is looked up in this order:

1. The provider's environment variable, such as `OPENROUTER_API_KEY`.
2. The key saved for that provider in Windows Credential Manager, as a generic credential named `MakingRest/<provider>`, such as `MakingRest/openrouter`.

So an environment variable always wins, and the CLI and the desktop app find the same keys. Keys are never written to the config file. With `MAKINGREST_KEY_STORE=none` set, the saved keys are not read, and only environment variables count; the command-line tests set it so a key saved on the machine does not change what they see.

The easiest way is the app: Settings, Keys. Paste the key, press Save, then Test. The window only ever learns whether a key is set and where it came from. It never gets the key back. First-run setup links directly to model keys.

From a terminal:

```
makingrest keys set openrouter     # asks for the key without showing it
makingrest keys list               # set or not set for each provider, never the key
makingrest keys remove openrouter  # removes the saved key, not the environment variable
```

`keys set` also reads one line from standard input when it is piped, which suits scripts.

**Test.** The Test button makes the smallest call that proves a key works. For OpenRouter it is a one word chat with `openrouter/free`, OpenRouter's [router over its free models](https://openrouter.ai/docs/guides/routing/routers/free-models-router), which also costs nothing. For the others it lists the provider's models, which costs nothing: `GET /models` for OpenAI compatible providers, and the matching list endpoint for a config-defined Anthropic or Gemini provider.

**Linux.** There is no key store on Linux, so `keys set` says so and keys come from environment variables only.

To use an environment variable instead, on Windows set it for your user and open a new terminal:

```
[Environment]::SetEnvironmentVariable('OPENROUTER_API_KEY', '<your key>', 'User')
```

On Linux, `export OPENROUTER_API_KEY=<your key>` in your shell profile.

A key is sent only in the request header its provider expects: `Authorization: Bearer` for OpenAI compatible servers, `api-key` for Azure, `x-api-key` for a config-defined Anthropic provider, and `x-goog-api-key` for a config-defined Gemini provider. It is never put in a URL, written to the event log, printed, or included in an error message. Error text from a provider has any key in it replaced with `<redacted>`.

## Provider notes

**Streaming.** Every provider's replies stream by default: Anthropic's as message events, OpenAI style providers' with `"stream": true`, and Gemini's from `streamGenerateContent`. The run view shows a reply while it is written, and a long reply is not lost: many gateways drop a connection that stays quiet for a couple of minutes, which cuts off a plain request to a model that thinks for a long time. A streamed reply may run as long as the model keeps writing; `timeout_secs` (default 300) is then the longest it may go quiet. Keep-alive notes (`: OPENROUTER PROCESSING`), blank lines and bare spaces count as quiet: a request stuck in a provider's queue sends them for as long as it waits, and the call ends when they have gone on for `timeout_secs`, to be tried again. OpenAI style requests also ask for the token counts at the end of the stream (`stream_options`), and stop asking if the server refuses that. A server that ignores `stream` and answers in one piece still works. Turn streaming off for a proxy that cannot take it:

```
[providers.lab]
stream = false
```

**OpenRouter.** `--model openrouter:<vendor>/<model>`, for example `openrouter:minimax/minimax-m4` or `openrouter:z-ai/glm-5.4`. OpenRouter returns reasoning as `reasoning_details`, which MakingRest sends back as described under reasoning below. Free and stealth models may log prompts on the provider side, so do not send anything private to them.

**OrcaRouter.** `--model orcarouter:<vendor>/<model>`, using the model ids OrcaRouter lists. It speaks the OpenAI chat API, so it works like any OpenAI compatible provider. Costs show only when you set a price for the model (see Costs), because MakingRest reads a reported cost only from OpenRouter's format.

**Silk Compute.** `--model silkcompute:<model>`, such as `silkcompute:glm-5.4-uncensored`, using the ids Silk Compute lists. It speaks the OpenAI chat API, and its models are open weight models with refusals removed. As with OrcaRouter, set a price for a model to see its costs.

**Azure OpenAI.** The model id is your deployment name. Set the endpoint and API version, then run:

```
[Environment]::SetEnvironmentVariable('AZURE_OPENAI_ENDPOINT', 'https://<resource>.openai.azure.com', 'User')
[Environment]::SetEnvironmentVariable('AZURE_OPENAI_API_VERSION', '2024-10-21', 'User')
makingrest run --goal "..." --model azure:<deployment name>
```

With an API version set, requests go to `/openai/deployments/<deployment>/chat/completions?api-version=...`. To use Azure's newer v1 API instead, leave the version unset and point the base URL at `https://<resource>.openai.azure.com/openai/v1`.

**Ollama, LM Studio, vLLM, llama.cpp.** Start the server, then use its model name, such as `ollama:llama3.2` or `lmstudio:qwen2.5-coder-7b-instruct`. No key is needed. If the variable in the table is set, its value is sent as a bearer token, which suits a vLLM or llama.cpp server started with `--api-key`. Pick a model that handles tool calls well. Small local models often do not. The context window these servers use depends on how they were started, so tell MakingRest what it is (see Capabilities below).

**Venice.** `--model venice:<model>`, for example `venice:qwen-4-max` or `venice:venice-uncensored-1-2`. Venice speaks OpenAI chat completions at `https://api.venice.ai/api/v1` with a bearer key from `VENICE_API_KEY`. Venice adds its own system prompt to every chat unless told not to, and that prompt would sit in front of MakingRest's instructions, so MakingRest sends `venice_parameters.include_venice_system_prompt = false` by default. To change that, or to use other Venice parameters, set the whole object in the config file:

```
[providers.venice.extra_body.venice_parameters]
include_venice_system_prompt = false
enable_web_search = "auto"
```

**UncensuredAI.** `--model uncensuredai:<model>`, for example `uncensuredai:glm-5.3-flash-abliterated`, `uncensuredai:deepseek-v4.1-flash-abliterated` or `uncensuredai:kimi-k3.1-pro-abliterated`. It speaks OpenAI chat completions at `https://uncensuredai.com/v1` with a bearer key from `UNCENSURED_API_KEY`, bills prepaid credit per million tokens, and lists the models your key can use at `GET https://uncensuredai.com/v1/models`. Tool calling, images and context windows depend on the model, so set the real window in `[models."uncensuredai:<model>"]` if the 128,000 token guess is wrong.

Venice adds and retires models often, so read the current ids from `GET https://api.venice.ai/api/v1/models` rather than from a list. Unknown hosted models are treated as taking images with a 128,000 token window, which fits most Venice text models. Set the real window in `[models."venice:<model>"]` if you want more (see Capabilities below).

**xAI, Groq, Together, DeepSeek, Mistral.** Set the key and use the provider's own model id, such as `xai:grok-4.7`, `groq:openai/gpt-oss-120b`, or `deepseek:deepseek-flash`.

**Anything else that speaks OpenAI chat completions.** Use `compat` with a base URL and, if it needs one, the name of the variable holding its key:

```
makingrest run --goal "..." --model compat:<model id> --base-url https://example.com/v1 --api-key-env EXAMPLE_API_KEY
```

or give it a name in the config file, as below.

## The config file

The config file is optional. It lives at `config.toml` in the state folder, which is `%LOCALAPPDATA%\MakingRest\config.toml` on Windows and `~/.local/state/makingrest/config.toml` on Linux. `--config <file>` or the `MAKINGREST_CONFIG` variable point somewhere else.

```
# Used when --model is not given.
default_model = "openrouter:minimax/minimax-m4"

# A provider of your own. kind is openai_compat (the default for a new name),
# azure_openai, anthropic, or gemini.
[providers.lab]
kind = "openai_compat"
base_url = "http://10.0.0.5:8000/v1"
api_key_env = "LAB_API_KEY"
default_model = "qwen3-32b"
# Longest a request may take; for a streamed reply, the longest it may go quiet.
timeout_secs = 300
headers = { "X-Team" = "infra" }
# Header values read from environment variables, for anything secret.
header_envs = { "X-Gateway-Token" = "LAB_GATEWAY_TOKEN" }
# Added to the top level of every request body.
extra_body = { temperature = 0.2 }
# details (the default), content, or none. See Reasoning below.
reasoning_passback = "details"

[providers.lab.capabilities]
context_window = 65536

# Changing a built in provider works the same way.
[providers.openrouter]
extra_body = { reasoning = { effort = "low" } }

# Settings for one model, keyed by the full spec.
[models."ollama:llama3.2-vision"]
images = true
context_window = 32768

[models."venice:qwen-4-max"]
context_window = 128000
max_output_tokens = 16000

# Prices in US dollars per million tokens, for costs next to the token counts.
[models."lab:qwen3-32b"]
input_price = 0.4
output_price = 1.2
cached_price = 0.1
```

With the `lab` provider above, `--model lab` uses `qwen3-32b`, and `--model lab:other-model` picks another one. The menu builder's AI helper in the desktop app also uses `default_model` (and its key) unless a request names another model. Game memory briefs and cheat recipes are rendered deterministically and need no model key; see [cheat-memory.md](cheat-memory.md).

A config file with `api_key` in it is refused, with a message saying to use `api_key_env`.

### Config-defined OpenAI, Anthropic, and Gemini

These three APIs are not built in presets any more. Their adapters remain, so define a provider when you want them:

```toml
[providers.openai]
kind = "openai_compat"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
default_model = "gpt-4.1"

[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"
default_model = "claude-sonnet-4-5"

[providers.gemini]
kind = "gemini"
base_url = "https://generativelanguage.googleapis.com/v1beta"
api_key_env = "GEMINI_API_KEY"
default_model = "gemini-2.5-flash"
```

**OpenAI.** `--model openai:<model>`. If you set a reply limit in the config file, it is sent as `max_completion_tokens`, which newer OpenAI models need. An `effort` setting is sent as `reasoning_effort` (`reasoning.effort` on OpenRouter), with `xhigh` and `max` sent as `high`. A `reasoning_effort` in `extra_body` wins over it.

**Anthropic.** `--model anthropic:<model>`. The API needs a reply limit on every request. It comes from the model's `max_output_tokens`, which defaults to 64000 for current Claude models and is never set above what the model allows.

Claude 4.6 and later models always think, and you set how hard with `effort`: `low`, `medium`, `high`, `xhigh`, or `max`. Leave it out to use the model's own default. MakingRest asks for a summary of the reasoning, which goes in the log and the run view.

```
[models."anthropic:claude-opus-5-5"]
effort = "xhigh"
```

Earlier models, such as Claude Sonnet 4.5, take a thinking budget instead. Newer models refuse a budget, so it is only sent to the models that take one:

```
[models."anthropic:claude-sonnet-4-5"]
thinking_budget = 8000
```

The budget is added to the reply limit, so the visible reply keeps its room.

The start of each request is marked for Anthropic's prompt cache, which makes the repeated part of every turn much cheaper. Turn it off for a proxy that cannot take it:

```
[providers.anthropic]
prompt_cache = false
```

**Gemini.** `--model gemini:<model>`. Tool schemas are trimmed to the JSON Schema keywords Gemini accepts. `thinking_budget` works here too and also asks for thought summaries, which go in the log.

## Which setting wins

When the same thing is set in more than one place, the first one in each list wins.

* Model: `--model`, then `[roles] planner` when the run has an executor, then `default_model` in the config file.
* Executor: `--executor`, then `[roles] executor`. `--no-executor` turns it off for one run.
* Effort: `[roles] planner_effort` for the run's model (the planner, when the run hands work off) or `executor_effort` for the executor, then `[models."<provider>:<model>"]`, then `[providers.<name>]`. Settings in the app sets both roles' effort next to their models.
* Model id, when the spec is only a provider name: `default_model` under that provider.
* Base URL: `--base-url`, then the `<PROVIDER>_BASE_URL` variable (for example `OPENROUTER_BASE_URL` or `LAB_BASE_URL`, and `AZURE_OPENAI_ENDPOINT` for Azure), then `base_url` in the config file, then the built in default.
* Key variable: `--api-key-env`, then `api_key_env` in the config file, then the built in one. The key itself always comes from that variable.
* Capabilities and reply limits: `[models."<provider>:<model>"]`, then `[providers.<name>.capabilities]`, then the built in guess.
* Thinking budget: `[models."<provider>:<model>"]`, then `[providers.<name>]`.

## Costs

The run view, `makingrest status`, and the run list show what a run cost next to its token counts, for the planner and each executor too.

* OpenRouter reports the cost of every reply, so its models need no setup.
* Models on a local server, and OpenRouter models whose id ends in `:free`, cost $0.
* For any other model, set `input_price` and `output_price` (and `cached_price` if the provider charges less for cached input) under `[models."<provider>:<model>"]`. Prices change too often to keep a built in table, so there is none.

Without a reported cost or a price, no cost is shown. When only some replies had one, the cost reads "at least".

## Capabilities

Each model has a small record of what it can do:

* `tools`: takes tool definitions. A model marked without tools is refused, because MakingRest needs them.
* `images`: takes image input. `--image` with a model marked without images is refused before the run starts.
* `reasoning`: returns reasoning that may need to be sent back.
* `context_window`: tokens the model can hold. The runtime uses this to decide when to compact the conversation.
* `max_output_tokens`: the reply limit for APIs that need one.

The built in values are guesses from the model name. Current Claude, Gemini, and GPT models are known, along with a few families that are text only, such as DeepSeek and GPT 3.5.

A model the table does not know is treated differently depending on where it runs:

* On a hosted provider, it is assumed to take images, with a 128000 token window. If it cannot take images, the provider refuses the request and says so. This covers OpenRouter, xAI, Groq, Together, Mistral, Azure, and `compat` or a config defined provider pointed at a remote server.
* On a local server, it is assumed to be text only, with an 8192 token window, unless the name says otherwise, for example `llava`, `vision`, or `gemma3`. Some local servers drop images without an error, so assuming they work would fail quietly. A server counts as local when the provider is `ollama`, `lmstudio`, `vllm`, or `llamacpp`, or when its base URL points at this machine: `localhost`, `127.0.0.1` or anything else under `127.`, `::1`, or `0.0.0.0`.

`makingrest run` prints what it assumed on the `model` line at the start, and the config file corrects anything it got wrong, for example `images = true` under `[models."ollama:my-vision-model"]`.

## Reasoning

Some models return their reasoning along with the reply, and some of them want it back on the next turn, especially while tool calls are going on. MakingRest keeps it on the assistant message, writes it to the event log with the reply, and resends it in the provider's own format:

* OpenRouter and other OpenAI compatible servers: the `reasoning_details` array of the latest reply goes back unchanged. Older replies send back only the blocks the provider checks, those with a signature or encrypted data; plain reasoning text from them stays behind, since an open model can think tens of thousands of tokens in one reply and every later request would carry them. Plain `reasoning` or `reasoning_content` text is logged. It is sent back as `reasoning_content` only when the provider has `reasoning_passback = "content"`, which some servers want for thinking with tool calls. `reasoning_passback = "none"` sends nothing back.
* A config-defined Anthropic provider: `thinking` and `redacted_thinking` blocks, signatures included, go back with the rest of the assistant turn exactly as received.
* A config-defined Gemini provider: parts carrying a `thoughtSignature` go back exactly as received, so each signature stays on its part.

Reasoning from one provider is never sent to another. `makingrest log` marks replies that came with reasoning, and `makingrest log --json` shows it in full.

## Errors and retries

A 429, any 5xx (including Anthropic's 529), or a network failure is retried. A model call gets three attempts in all, or after a 429 up to ten, for as long as the waits add up to three minutes or less: free and shared model pools often turn requests away for a minute or two. A 429 that names a quota for the whole day, such as OpenRouter's `free-models-per-day`, is not retried: waiting minutes does not lift it, so the run ends at once and says so. Before each retry, MakingRest waits as long as the provider asked, if it asked:

* a `Retry-After` header, as a number of seconds or an HTTP date,
* a `retry-after-ms` header, which OpenAI and Azure send and which wins because it is more precise,
* or, for Gemini, the `retryDelay` in the `RetryInfo` detail of the error body.

A wait longer than 60 seconds is cut to 60. Without any of these, the wait is 2 seconds, then 4, or after a 429, 5, 10, 20, 40, then 60 seconds. After a second 429 in a row the wait is at least that backoff even when the provider asks for less, since OpenRouter asks for 5 seconds again and again while a free model is busy. If the wait would run past the run's time budget, the run ends instead of waiting. The `model_error` event records the wait the provider asked for and the wait used, and `makingrest log` shows it, as in `retrying in 7.0s`.

A 401 or 403 ends the run and the message says to check the key. Other 4xx errors end the run with the provider's own message.
