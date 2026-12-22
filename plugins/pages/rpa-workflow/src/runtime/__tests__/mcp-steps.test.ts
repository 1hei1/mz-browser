import { describe, expect, it } from 'vitest';
import { buildWorkflowSteps } from '../../components/task-editor/workflow-mapper';
import { normalizeSteps } from '../mcp-steps';
import { validateSteps } from '../validate-workflow';

// Fork 新增：MCP 文档里的 config.target 写法和编辑器的平铺写法都要能通过校验（BUG-02）
describe('MCP step targets', () => {
  const nameOf = (type: string) => `name-${type}`;

  it('accepts the documented nested target as well as flat selectors', () => {
    const [nested, flat, plain, alias] = normalizeSteps(
      [
        { type: 'click', config: { target: { selector: '#t', selectorBy: 'css', timeout: 5000 } } },
        { type: 'click', config: { selector: '#t' } },
        { type: 'input', config: { target: '#q', text: 'hi' } },
        { type: 'click', config: { target: { by: 'xpath', value: '//button' } } },
      ],
      nameOf
    );
    expect(nested.config).toEqual({ selector: '#t', selectorBy: 'css', timeout: 5000 });
    expect(flat.config).toEqual({ selector: '#t' });
    expect(plain.config).toEqual({ selector: '#q', text: 'hi' });
    expect(alias.config).toEqual({ selector: '//button', selectorBy: 'xpath' });
  });

  it('nested targets pass validation', () => {
    const steps = normalizeSteps([{ type: 'click', config: { target: { selector: '#t' } } }], nameOf);
    const built = buildWorkflowSteps(steps);
    expect(validateSteps(built)).toEqual([]);
    expect(built[0].target).toMatchObject({ by: 'css', value: '#t' });
  });
});
