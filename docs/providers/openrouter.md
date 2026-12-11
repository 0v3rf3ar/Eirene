# OpenRouter

Run `/connect openrouter` and enter an OpenRouter API key. Headless runs can
read `OPENROUTER_API_KEY` or `EIRENE_OPENROUTER_API_KEY`.

```sh
eirene --list-models openrouter
eirene --provider openrouter --model openrouter/auto -p "Summarize this project"
```

The model picker lists models with advertised tool support first. Eirene streams
answers, passes reasoning details between tool calls, and reports cached prompt
tokens in usage. A stable session ID helps OpenRouter route turns to the same
endpoint. Claude models use OpenRouter’s automatic prompt cache breakpoints.
Cache hits depend on the endpoint, prefix size, and cache lifetime.
[OpenRouter prompt caching](https://openrouter.ai/blog/tutorials/prompt-caching-sticky-routing/)

`/fast on` asks OpenRouter to prioritize time to first token. Fast routing has
its own session ID. `/fast off` restores default routing.
[OpenRouter routing](https://learn.openrouter.ai/courses/control-routing/provider-selection)

## Request compression

Eirene negotiates compressed responses separately from uploads. Agent requests
use gzip on the official Anthropic endpoint and Zstandard on local Ollama when
the payload is large enough and compression saves bytes. If an endpoint rejects
the encoding before generation, Eirene retries the request uncompressed.

OpenAI documents Zstandard for its Responses API. To use that endpoint with an
OpenAI API key, set `"api": "responses"` under the `chatgpt` provider.
[OpenAI request compression](https://developers.openai.com/api/docs/guides/production-best-practices#compress-request-bodies)

```json
{
  "connection": {
    "providers": {
      "chatgpt": { "api": "responses" },
      "custom-openai": {
        "base_url": "https://your-provider.example/v1",
        "request_compression": "gzip"
      }
    }
  }
}
```

For a deployment that accepts compressed uploads, set `request_compression` to
`gzip` or `zstd` in its provider entry. Set it to `off` to disable compressed
uploads. OpenRouter uses uncompressed uploads by default.
