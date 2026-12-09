# Security Policy

MakingRest is built to drive a real desktop and run commands, so security problems here can have real consequences.

## Reporting a vulnerability

Please do not open a public issue for a security problem. Use GitHub private vulnerability reporting on this repository (the Security tab, then Report a vulnerability). Include what you found, how to reproduce it, and what you think the impact is.

You can expect an acknowledgement within a few days. Fixes are released as soon as they are ready, and reporters are credited unless they ask not to be.

## Supported versions

Only the latest release is supported.

## Things that count as security problems

* Running actions or commands the user did not allow.
* Escaping a configured sandbox or permission boundary.
* Leaking API keys, tokens, or screen contents.
* Memory or log files that expose secrets.
