---
title: Summaries
summary: Having a language model write up a call, with a provider and a key you choose.
section: After the call
order: 22
---

After a call, Cubie can write up what happened in it: what was decided, the action items, the open questions and each person's main points, in the language of the call.

The summary is written by a language model you connect yourself, with your own API key. The call's transcript goes from your Mac straight to that provider, and nowhere else.

## Connect a provider

Open **Settings → Summaries** and connect one of:

- Claude
- OpenAI
- Gemini
- OpenRouter
- DeepSeek
- GLM
- **Other**: any service that speaks the OpenAI chat API, with its address

Paste the provider's API key. It's saved in your Mac's Keychain.

Under each provider, add the models you want to use and set each one's effort. Mark the one that writes your summaries. **Test** checks that a model answers.

## Summarize a call

On Home, open a past call and choose the **Summary** tab. The first time it offers **Set up summaries**; after that, the summary is written when you ask for it.

**Copy** copies the summary; **Summarize again** writes a new one. The tab says which provider and model wrote it.

## Calls without a transcript

A call you recorded but didn't transcribe is transcribed on your Mac first, with the speech model from **Settings → Transcription**. If each voice was kept in its own file, each is written under its own name.

A call with neither a transcript nor a recording has nothing to summarize.
