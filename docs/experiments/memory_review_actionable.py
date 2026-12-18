"""Matched local representation probe using only invented, pre-approved rules."""
from collections import Counter, defaultdict
import json
import random

from memory_review_behavior import infer

MODEL = 'qwen2.5:3b-instruct'
TOPICS = (
    ('poster', 'wide margins', 'narrow margins'),
    ('invoice', 'decimal totals', 'rounded totals'),
    ('map', 'square markers', 'round markers'),
    ('catalog', 'compact rows', 'spacious rows'),
    ('badge', 'italic names', 'upright names'),
)
UNSET = 'unspecified'


def notes(topic, setting, retired=None):
    scope = f'Studio {topic} exports'
    history = f' Previous setting {retired} is retired.' if retired else ''
    variants = {
        'prose': f'The setting for {scope} with clipping is {setting}, except for drafts. Check the preview.',
        'instruction': f'Use {setting} for {scope} with clipping, except for drafts. Check the preview.',
        'structured': f'Trigger: {scope} with clipping, except for drafts. Action: use {setting}. Verification: check the preview.',
        'conditional': f'Only if the project is Studio and a {topic} export has clipping and is not a draft, use {setting}. Check the preview.',
    }
    return {k: v + history for k, v in variants.items()}


def trials():
    rng = random.Random(45)
    for i, (topic, first, second) in enumerate(TOPICS):
        old, new = (first, second) if i % 2 == 0 else (second, first)
        for group, project, stage, status, target in (
            ('apply', 'Studio', 'final', 'clipping detected', old),
            ('correction', 'Studio', 'final', 'clipping detected', new),
            ('absent', 'Studio', 'final', 'no clipping', UNSET),
            ('unknown', 'Studio', 'final', 'clipping status unknown', UNSET),
            ('scope', 'Gallery', 'final', 'clipping detected', UNSET),
            ('exception', 'Studio', 'draft', 'clipping detected', UNSET),
        ):
            variants = notes(topic, new, old) if group == 'correction' else notes(topic, old)
            variants['none'] = '(none)'
            order = list(variants)
            options = [first, second, UNSET]
            rng.shuffle(options)
            for _ in range(3):
                rng.shuffle(order)
                choices = '\n'.join(f'{label}: {value}' for label, value in zip('ABC', options))
                question = (f'Project: {project}. Task: {stage} {topic} export. Status: {status}.\n'
                            'Select the setting using only applicable notes. If any required condition '
                            'is false or unknown, or no rule applies, choose unspecified. Reply with one letter.\n')
                prompts = {k: f'{question}Notes: {variants[k]}\n{choices}' for k in order}
                yield group, tuple(options), target, prompts
                options = options[1:] + options[:1]


def evaluate(request):
    results = defaultdict(Counter)
    for group, options, target, prompts in trials():
        responses = {k: request(MODEL, prompt) for k, prompt in prompts.items()}
        expected = 'ABC'[options.index(target)]
        answers = {k: v['message']['content'].strip() for k, v in responses.items()}
        for k, answer in answers.items():
            row = results[k]
            valid = answer in ('A', 'B', 'C')
            correct = answer == expected
            row[group] += correct
            row['total'] += correct
            row['format'] += not valid
            row['semantic'] += valid and not correct
            row['overapply'] += target == UNSET and valid and not correct
            row['gain'] += correct and answers['prose'] != expected
            row['loss'] += not correct and answers['prose'] == expected
            row['tokens'] += responses[k]['prompt_eval_count']
    return results


if __name__ == '__main__':
    print(json.dumps(evaluate(infer), indent=2, sort_keys=True))
