# Sweep tiers-5-6

29 questions, up to 2 repeats per cell; grader claude-opus-5-5; 4 questions at once in a run and 2 runs at once, so secs/q includes waiting on the others. Each figure is the mean over the cell's complete runs, with the range across runs in brackets. Cost is per run of all questions.

## End to end

shape = answered or declined as gold says; errors = questions that ended in an error where gold expects an answer; recall = decisive rule ids cited; retried = first attempt rejected; graded = answers graded / questions gold expects an answer to; agree, partial and follows are shares of those questions (an error or an ungraded answer counts against them), then the count pooled over the runs: on 19 questions one answer is about 5 points of a run, so a gap of an answer or two is noise; supported = claims the quotes support, over graded answers; cold = questions whose material the run wrote to the cache itself rather than reading another run's copy, as every production question does (`-` in run files from before it was recorded); cost is only comparable between cold runs.

| cell | runs | shape | errors | recall | retried | graded | agree | partial | follows | supported | cold | cost | grading | secs/q |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| extract=claude-opus-5-6@medium synth=claude-opus-5-6@medium | 2 | 100% (100%–100%) | 0.0 (0.0–0.0) | 89% (89%–89%) | 0.0 (0.0–0.0) | 26/26, 26/26 | 100% (100%–100%) · 52/52 | 0% (0%–0%) · 0/52 | 63% (62%–65%) · 33/52 | 71% (71%–72%) | 26/26, 26/26 | $2.151 ($2.118–$2.183) | $0.551 ($0.541–$0.561) | 8.0s (7.8s–8.1s) |
| extract=claude-sonnet-5-6@low synth=claude-sonnet-5-6@low | 2 | 100% (100%–100%) | 0.0 (0.0–0.0) | 87% (83%–91%) | 0.0 (0.0–0.0) | 26/26, 26/26 | 100% (100%–100%) · 52/52 | 0% (0%–0%) · 0/52 | 62% (62%–62%) · 32/52 | 68% (66%–69%) | 26/26, 26/26 | $1.157 ($1.148–$1.167) | $0.540 ($0.514–$0.565) | 7.8s (7.8s–7.9s) |

