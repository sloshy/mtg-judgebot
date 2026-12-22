# Sweep 5-6

27 questions, up to 2 repeats per cell; grader claude-opus-5-5; 4 questions at once in a run and 3 runs at once, so secs/q includes waiting on the others. Each figure is the mean over the cell's complete runs, with the range across runs in brackets. Cost is per run of all questions.

## Extraction

source = source matches gold; cards = resolved cards equal gold; primary = primary category among gold's; shown = gold rule ids the synthesis prompt would show.

| cell | runs | source | cards | primary | shown | errors | cost | secs/q |
|---|---|---|---|---|---|---|---|---|
| claude-opus-5-6@low | 2 | 100% (100%–100%) | 100% (100%–100%) | 94% (92%–96%) | 76% (74%–77%) | 0.0 (0.0–0.0) | $0.164 ($0.161–$0.167) | 1.9s (1.8s–2.0s) |
| claude-opus-5-6@medium | 2 | 100% (100%–100%) | 100% (100%–100%) | 96% (96%–96%) | 77% (77%–78%) | 0.0 (0.0–0.0) | $0.155 ($0.152–$0.158) | 2.1s (2.1s–2.2s) |
| claude-sonnet-5-6@low | 2 | 100% (100%–100%) | 100% (100%–100%) | 98% (96%–100%) | 81% (79%–83%) | 0.0 (0.0–0.0) | $0.082 ($0.076–$0.088) | 1.8s (1.8s–1.8s) |
| claude-sonnet-5-6@medium | 2 | 100% (100%–100%) | 100% (100%–100%) | 98% (96%–100%) | 77% (77%–78%) | 0.0 (0.0–0.0) | $0.092 ($0.089–$0.094) | 2.2s (2.1s–2.2s) |

## Synthesis

shape = answered or declined as gold says; errors = questions that ended in an error where gold expects an answer; recall = decisive rule ids cited; retried = first attempt rejected; graded = answers graded / questions gold expects an answer to; agree, partial and follows are shares of those questions (an error or an ungraded answer counts against them), then the count pooled over the runs: on 19 questions one answer is about 5 points of a run, so a gap of an answer or two is noise; supported = claims the quotes support, over graded answers; cold = questions whose material the run wrote to the cache itself rather than reading another run's copy, as every production question does (`-` in run files from before it was recorded); cost is only comparable between cold runs.

| cell | runs | shape | errors | recall | retried | graded | agree | partial | follows | supported | cold | cost | grading | secs/q |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| extract=gold synth=claude-opus-5-6@low | 2 | 100% (100%–100%) | 0.0 (0.0–0.0) | 88% (86%–91%) | 0.0 (0.0–0.0) | 24/24, 24/24 | 100% (100%–100%) · 48/48 | 0% (0%–0%) · 0/48 | 58% (54%–62%) · 28/48 | 72% (72%–72%) | 24/24, 24/24 | $1.871 ($1.857–$1.885) | $0.501 ($0.492–$0.510) | 5.2s (5.2s–5.3s) |
| extract=gold synth=claude-opus-5-6@medium | 2 | 100% (100%–100%) | 0.0 (0.0–0.0) | 90% (88%–91%) | 0.0 (0.0–0.0) | 24/24, 24/24 | 100% (100%–100%) · 48/48 | 0% (0%–0%) · 0/48 | 52% (50%–54%) · 25/48 | 68% (67%–70%) | 24/24, 24/24 | $1.858 ($1.857–$1.859) | $0.510 ($0.504–$0.516) | 5.3s (5.2s–5.5s) |
| extract=gold synth=claude-sonnet-5-6@low | 2 | 100% (100%–100%) | 0.0 (0.0–0.0) | 91% (91%–91%) | 0.0 (0.0–0.0) | 24/24, 24/24 | 100% (100%–100%) · 48/48 | 0% (0%–0%) · 0/48 | 56% (54%–58%) · 27/48 | 69% (68%–70%) | 24/24, 24/24 | $0.989 ($0.982–$0.996) | $0.466 ($0.463–$0.468) | 5.5s (5.5s–5.5s) |
| extract=gold synth=claude-sonnet-5-6@medium | 2 | 100% (100%–100%) | 0.0 (0.0–0.0) | 92% (91%–93%) | 0.0 (0.0–0.0) | 24/24, 24/24 | 100% (100%–100%) · 48/48 | 0% (0%–0%) · 0/48 | 60% (58%–62%) · 29/48 | 73% (72%–74%) | 24/24, 24/24 | $1.017 ($1.015–$1.019) | $0.454 ($0.439–$0.470) | 6.2s (6.1s–6.2s) |

