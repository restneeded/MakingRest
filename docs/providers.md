# Model providers

| Step | In the app | In a terminal |
| --- | --- | --- |
| 1. Add a key | Settings, Keys: paste, Save, Test | `makingrest keys set openrouter` |
| 2. Pick a model | Settings, Model | `--model <provider>:<model>` |
| 3. See what is ready | Settings, Keys | `makingrest providers` |

```
makingrest run --goal "..." --model openrouter:minimax/minimax-m4
```

Everything after the first colon is the model id, exactly as the provider writes it. The model must support tool calls.

**On this page:** [choose a model](#choosing-a-provider-and-model), [providers and key names](#built-in-providers), [keys](#setting-a-key), [provider notes](#provider-notes), [costs](#costs), [fix a problem](#errors-and-retries). To add your own provider, see [config.md](config.md#providers).

## Choosing a provider and model

| You want | Try |
| --- | --- |
| Low cost with refusals removed | `venice:deepseek-v4-1-flash-1214-unrestricted` |
| Harder reverse engineering with refusals removed | `venice:obliteratus-kimi-k3-1-pro` or `silkcompute:glm-5.4-uncensored` |
| A strong planner with a cheap executor | Kimi K3.1 Pro or GLM-5.4 with DeepSeek V4.1 Flash |
| Many standard models on one key | `openrouter` or `orcarouter` |
| Nothing sent to a provider | `ollama`, `lmstudio`, `vllm`, or `llamacpp` |

These picks and the table below are rough guidance. MakingRest has not benchmarked these models.

### What each model is good for

| Model | Good for | Watch out for | Images | Context | Scores |
| --- | --- | --- | --- | --- | --- |
| Kimi K3.1 Pro | Coding, reverse engineering, long runs | High cost | yes | 1M | 43 / 49 / 64 |
| GLM-5.4 | Coding, and reverse engineering for less | Medium cost | yes | 1M | 37 / – / – |
| GLM-5.3 | Reading decompiled code | Poor on the desktop | no | 1M | – / 40 / 36 |
| DeepSeek V4.1 Flash | Best value for coding, searches, and long runs | Set `images = true` ([how](config.md#models)) | yes | 1M | 40 / 49 / – |
| GLM-5.3 Flash | Executor work and triage | Fair at coding | yes | 1M | 26 / 37 / 50 |
| Qwen4 35B A3B | Simple edits at the lowest cost | Weak on hard targets | yes | 1M | 24 / – / – |
| Hy4 | Reverse engineering, desktop | Thinks at length | yes | 1M | 32 / – / 58 |
| Ergo 1.0 | Security work | Poor on the desktop | no | 1M | 35 / – / – |
| MiniMax M4 | Coding, long runs | May refuse | yes | 1M | 43 / – / – |
| Qwen4 Max | Coding, long runs | May refuse | yes | 1M, 262K on Venice | 39 / – / – |
| Grok 4.7 | Coding, desktop | May refuse; double price from 200K tokens | yes | 500K | 34 / 42 / 56 |
| Mistral Large 4 | Coding, long runs | May refuse | yes | 1M | 24 / 41 / 51 |
| GPT-OSS 120B | Light coding at low cost | May refuse; poor on the desktop | no | 131K | – / – / – |

Scores are intelligence / coding agent / cyber, higher is better, from Artificial Analysis by way of [OpenRouter's model list](https://openrouter.ai/api/v1/models). A dash means none was listed. They measure the original models; removing refusals can change quality.

### Prices: refusals removed

US dollars per million tokens, as input / cached input / output, read on **2026-12-24**. Prices change often, so check the source before a long run. Most of a long run's input is cached, so the cached price often matters most.

| Base model | Silk Compute | Venice | UncensuredAI |
| --- | --- | --- | --- |
| Kimi K3.1 Pro | `kimi-k3.1-pro-uncensored`<br>2.80 / 0.28 / 8.00 | `obliteratus-kimi-k3-1-pro`<br>1.00 / 0.10 / 5.00 | `kimi-k3.1-pro-abliterated`<br>3.00 / 0.25 / 5.25 |
| GLM-5.4 | `glm-5.4-uncensored`<br>1.20 / 0.16 / 2.20 | none | none |
| GLM-5.3 | `glm-5.3-uncensored`<br>1.50 / 0.30 / 3.00 | `abliteration-abliterated-model-large-v2`<br>1.50 / 0.15 / 2.50 | `glm-5.3-abliterated`<br>0.39 / 0.15 / 1.32 |
| DeepSeek V4.1 Flash 1214 | `deepseek-v4.1-flash-1214-uncensored`<br>0.24 / 0.042 / 0.90 | `deepseek-v4-1-flash-1214-unrestricted`<br>0.075 / 0.00375 / 0.30 | `deepseek-v4.1-flash-abliterated`<br>0.20 / 0.03 / 0.76 |
| GLM-5.3 Flash | `glm-5.3-flash-uncensored`<br>0.24 / 0.06 / 1.00 | `glm-5-3-flash-uncensored`<br>0.0825 / 0.0165 / 0.275 | `glm-5.3-flash-abliterated`<br>0.22 / 0.08 / 0.80 |
| Qwen4 35B A3B | `qwen4-35b-a3b-uncensored`<br>0.10 / 0.012 / 0.30 | none | `qwen4-35b-a3b-abliterated`<br>0.05 / 0.0075 / 0.16 |
| Hy4 | `hy4-uncensored`<br>1.60 / 0.30 / 3.20 | none | none |
| Ergo 1.0 (security tuned) | `ergo-1.0-cyber`<br>1.20 / 0.036 / 3.60 | none | none |
| Dolphin Mistral 24B (made for chat) | none | `venice-uncensored-1-2`<br>0.10 / none / 0.45 | none |

| Provider | Tool calls | Good to know | Sources |
| --- | --- | --- | --- |
| Silk Compute | Every model | Also sells monthly plans. GLM-5.3 is listed without a table price | [Prices](https://silkcompute.com/pricing), [models](https://silkcompute.com/llms.txt) |
| Venice | Every model above | Widest choice. Models can go with 7 days' notice | [Prices](https://docs.venice.ai/overview/pricing), [models](https://api.venice.ai/api/v1/models), [retirements](https://docs.venice.ai/overview/deprecations) |
| UncensuredAI | Confirmed only for Qwen4 35B, so test first | Shared capacity, so expect some 429 errors | [Prices](https://uncensuredai.com/en/pricing), [capabilities](https://uncensuredai.com/model-capabilities.json) |

### Prices: standard models

These keep their normal refusals. Same units and date as above.

| Model | OpenRouter, from | OrcaRouter | Direct or other |
| --- | --- | --- | --- |
| Kimi K3.1 Pro | 0.30 / 0.15 / 8.00 | 2.00 / 0.20 / 10.00 | Together 2.00 / 0.20 / 10.00 |
| GLM-5.4 | 1.40 / 0.26 / 4.40 | 1.40 / 0.26 / 4.40 | Mistral 1.40 / 0.18 / 4.40 |
| DeepSeek V4.1 Flash 1214 | 0.02 / 0.018 / 0.10 | 0.15 / 0.003 / 0.60 | DeepSeek 0.15 / 0.003 / 0.60 off-peak, double at peak |
| GLM-5.3 Flash | 0.075 / 0.015 / 0.25 | 0.15 / 0.03 / 0.50 | Together 0.15 / 0.03 / 0.50 |
| MiniMax M4 | 0.80 / 0.05 / 3.10 | 0.80 / 0.05 / 3.10 | Venice 1.00 / 0.0625 / 3.875 |
| Qwen4 Max | 1.425 / 0.0713 / 4.275 | 1.50 / 0.075 / 4.50 | Venice 1.875 / 0.09375 / 5.625 |
| Grok 4.7 | 2.00 / 0.50 / 6.00 | 2.00 / 0.50 / 6.00 | xAI 2.00 / 0.50 / 6.00, double from 200K tokens |
| Mistral Large 4 | 0.70 / 0.07 / 2.10 | not listed | Mistral 0.70 / 0.07 / 2.10 |
| GPT-OSS 120B | 0.09 / none / 0.36 | not listed | Groq 0.33 / none / 0.71 |

OpenRouter's hosts charge different prices for the same model, and pay-as-you-go adds a [5.5% fee](https://openrouter.ai/pricing).

Sources: [OpenRouter](https://openrouter.ai/api/v1/models), [OrcaRouter](https://api.orcarouter.ai/v1/models), [Together](https://docs.together.ai/docs/serverless/models), [DeepSeek](https://api-docs.deepseek.com/quick_start/pricing), [Mistral](https://mistral.ai/pricing/api), [xAI](https://docs.x.ai/developers/pricing), [Groq](https://console.groq.com/docs/models), [Azure OpenAI](https://azure.microsoft.com/en-us/pricing/details/azure-openai/).

## Built in providers

| Provider | Key variable | Example |
| --- | --- | --- |
| OpenRouter | `OPENROUTER_API_KEY` | `openrouter:z-ai/glm-5.4` |
| OrcaRouter | `ORCAROUTER_API_KEY` | `orcarouter:<vendor>/<model>` |
| Silk Compute | `SILK_API_KEY` | `silkcompute:glm-5.4-uncensored` |
| Venice | `VENICE_API_KEY` | `venice:qwen-4-max` |
| UncensuredAI | `UNCENSURED_API_KEY` | `uncensuredai:glm-5.3-flash-abliterated` |
| Refuseless | `REFUSELESS_API_KEY` | `refuseless:glm-5.3-flash-abliterated` |
| Azure OpenAI | `AZURE_OPENAI_API_KEY` | `azure:<deployment name>` |
| xAI | `XAI_API_KEY` | `xai:grok-4.7` |
| Groq | `GROQ_API_KEY` | `groq:openai/gpt-oss-120b` |
| Together AI | `TOGETHER_API_KEY` | `together:<model>` |
| DeepSeek | `DEEPSEEK_API_KEY` | `deepseek:deepseek-flash` |
| Mistral | `MISTRAL_API_KEY` | `mistral:<model>` |
| Claude Code (local) | none, uses the account in Claude Code | `claude-agent:opus` |
| Ollama, port 11434 | none needed | `ollama:llama3.2` |
| LM Studio, port 1234 | none needed | `lmstudio:qwen2.5-coder-7b-instruct` |
| vLLM, port 8000 | none needed | `vllm:<model>` |
| llama.cpp, port 8080 | none needed | `llamacpp:<model>` |
| Any OpenAI compatible server | the one you name | `compat:<model>` with `--base-url <url> --api-key-env <NAME>` |

The OpenAI, Anthropic, and Gemini APIs are not built in, but a few lines in the config file [add them](config.md#openai-anthropic-and-gemini).

## Setting a key

| To | Use |
| --- | --- |
| Save a key | Settings, Keys, or `makingrest keys set <provider>` |
| See which are set | `makingrest keys list` |
| Remove a saved key | `makingrest keys remove <provider>` |
| Use a variable on Windows | `[Environment]::SetEnvironmentVariable('OPENROUTER_API_KEY', '<your key>', 'User')`, then open a new terminal |
| Use a variable on Linux | `export OPENROUTER_API_KEY=<your key>` in your shell profile |

- Saved keys go in Windows Credential Manager. Linux has no key store, so use a variable there.
- A variable wins over a saved key.
- **Test** makes a free call to check the key.
- Keys are never shown again, logged, or written to the config file.

## Provider notes

| Provider | Note |
| --- | --- |
| OpenRouter | Free and stealth models may log prompts, so send them nothing private |
| OrcaRouter | Its OrcaCyber models need [business verification](https://docs.orcarouter.ai/getting-started/cyber-models) |
| Venice | Models come and go, so check the [current ids](https://api.venice.ai/api/v1/models). Its own system prompt is turned off |
| Azure OpenAI | Set `AZURE_OPENAI_ENDPOINT` to `https://<resource>.openai.azure.com` and `AZURE_OPENAI_API_VERSION` to a version such as `2024-10-21`. For the v1 API, leave the version unset and add `/openai/v1` to the endpoint |
| Claude Code (local) | Runs Claude Code on this computer. See [below](#claude-code-local) |
| Local servers | Start the server first and [set the context window](config.md#models), or 8,192 tokens is assumed. Small models often handle tool calls badly |

### Claude Code (local)

MakingRest runs the unmodified Claude Code program on this computer, with the account you set up in it. Your messages still go to Anthropic or your cloud provider. MakingRest is not made or endorsed by Anthropic. Read [Anthropic's terms for Claude Code](https://code.claude.com/docs/en/legal-and-compliance) first: they limit how a plan may be used from other software.

| Account | How to set it up |
| --- | --- |
| Claude plan or Console account | **Sign in** in the app, or `claude auth login` |
| API key | `ANTHROPIC_API_KEY`, or `apiKeyHelper` in Claude Code's settings |
| Amazon Bedrock, Google Vertex AI, Microsoft Foundry | As in [Claude Code's guide](https://code.claude.com/docs/en/third-party-integrations) |

| Step | In the app | In a terminal |
| --- | --- | --- |
| 1. Install | Settings, Keys, **Install Claude Code** | The [official installer](https://code.claude.com/docs/en/setup) |
| 2. Sign in, unless another account is set up | **Sign in**, then finish in the terminal and browser that open | `claude auth login` |
| 3. Pick a model | Settings, Model | `--model claude-agent:sonnet` |

- Models: `opus`, `sonnet`, `haiku`, `fable`, or a full id such as `claude-opus-5-6` or your cloud provider's. Your account decides which work.
- Claude Code picks the account. With `ANTHROPIC_API_KEY` set it uses that key and not your plan, and the key is billed. The card in Settings, Keys shows which kind is in use.
- Claude Code keeps its own credentials, and MakingRest does not read them.
- On a cloud provider, a short name can mean an older model with a smaller context. Use the full id there.
- Claude Code's own tools, plugins, hooks, and MCP servers are off, so only MakingRest's tools run.
- With a plan, runs count toward its limits. A run ends when the limit is reached.
- If `claude` is not found, set `MAKINGREST_CLAUDE_CLI` to its full path.
- Claude keeps its normal refusals.

## Costs

| Model | Cost shown |
| --- | --- |
| On OpenRouter | What OpenRouter reports |
| On a local server, or an OpenRouter id ending in `:free` | $0 |
| Claude Code (local) | Claude Code's estimate at API prices. A plan is not billed by it |
| Any other | Only after you [set its prices](config.md#models) |

"At least" means only some replies had a cost.

## Errors and retries

| You see | What happens | What to do |
| --- | --- | --- |
| 401 or 403 | The run ends | Check the key |
| 429, too many requests | Up to ten attempts, within about three minutes of waiting | Wait, or pick another model |
| 429 for a daily quota | The run ends | Wait for the quota to reset, or pick another model |
| 5xx or a network failure | Three attempts | Resume the run later |
| Any other 4xx | The run ends with the provider's message | Follow the message |
| Long replies cut off, or a proxy that cannot stream | | Set `timeout_secs` or `stream` in [config.md](config.md#providers) |

`makingrest log --run <id>` shows each retry and its wait.
