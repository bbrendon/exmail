import { describe, expect, it } from 'vitest';
import { caseStart, changeCase } from './textcase';

describe('changeCase', () => {
  it('sentence case capitalises after . ! ?', () => {
    expect(changeCase('hELLO wORLD. tHIS is fine! ok? yes', 'sentence').text).toBe('Hello world. This is fine! Ok? Yes');
  });
  it('lower and upper', () => {
    expect(changeCase('Hello World', 'lower').text).toBe('hello world');
    expect(changeCase('Hello World', 'upper').text).toBe('HELLO WORLD');
  });
  it('capitalizes each word, keeping apostrophes inside a word', () => {
    expect(changeCase("don't stop, believing", 'capitalize').text).toBe("Don't Stop, Believing");
  });
  it('carries the state over pieces', () => {
    const a = changeCase('hello ', 'sentence');
    expect(a.text).toBe('Hello ');
    expect(changeCase('world. next', 'sentence', a.state).text).toBe('world. Next');
    expect(changeCase('x', 'sentence', caseStart()).text).toBe('X');
  });
  it('keeps a character whose case form is longer', () => {
    expect(changeCase('straße', 'upper').text).toBe('STRAßE');
  });
});
