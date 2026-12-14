# simple-quiz

An interactive guessing game. In [main.op](src/main.op), `guard` retries a failed number conversion, `break` returns two labeled values from the loop, and `is` compares the guess with the answer.

## Setup

Use the `opal` alias or the full path to the `opalescent` binary. See [CONTRIBUTING.md](../../CONTRIBUTING.md) for full setup instructions.

## How to run

From this project directory:

```bash
opal run
```

The program prompts for your name, generates a random number between 1 and 5, then prompts you to guess. It reports whether your guess was correct, too low, or too high.
