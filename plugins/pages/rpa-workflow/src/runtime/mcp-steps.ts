import { COMPONENTS } from '../lib/step-catalog';
import { branchesOf, type EditorStep } from '../lib/step-tree';

type Payload = Record<string, unknown>;

const SELECTOR_BY = ['css', 'xpath', 'text', 'role', 'label', 'placeholder', 'testid'];

/**
 * Fork 新增：目标元素两种写法都认。文档写的是 `config.target: { selector, selectorBy, timeout }`，
 * 编辑器保存的是平铺在 config 里的 `selector / selectorBy / timeout`，这里统一成平铺的。
 * 也接受 `target` 直接是选择器字符串，以及 value / by / selector_by 这些别名。
 */
export function normalizeTarget(config: Payload, step: Payload = {}): Payload {
  const out: Payload = { ...config };
  const raw = out.target ?? step.target;
  delete out.target;
  const target: Payload = typeof raw === 'string' ? { selector: raw } : raw && typeof raw === 'object' ? (raw as Payload) : {};
  const pick = (...values: unknown[]) => values.find((value) => typeof value === 'string' && value.trim() !== '') as string | undefined;
  const selector = pick(out.selector, target.selector, target.value, target.css, target.query, step.selector);
  if (selector !== undefined) out.selector = selector;
  const by = pick(out.selectorBy, target.selectorBy, target.selector_by, target.by, target.type, out.selector_by, step.selectorBy);
  if (by !== undefined && SELECTOR_BY.includes(by.trim().toLowerCase())) out.selectorBy = by.trim().toLowerCase();
  delete out.selector_by;
  const timeout = [out.timeout, target.timeout, target.timeoutMs, step.timeout].find(
    (value) => typeof value === 'number' && Number.isFinite(value) && value > 0
  );
  if (timeout !== undefined) out.timeout = timeout;
  return out;
}

/** MCP 传来的步骤补全成编辑器的格式。类型必须是已知字符串，步骤 id 不能重复 */
export function normalizeSteps(raw: unknown[], nameOf: (type: string) => string): EditorStep[] {
  const seen = new Set<string>();

  const normalize = (item: unknown): EditorStep => {
    const input = (item ?? {}) as Payload;
    const type = input.type;
    if (typeof type !== 'string' || !COMPONENTS.some((component) => component.type === type)) {
      throw new Error(`Unknown step type: ${String(type)}`);
    }
    const id = typeof input.id === 'string' && input.id ? input.id : crypto.randomUUID();
    if (seen.has(id)) throw new Error(`Duplicate step id: ${id}`);
    seen.add(id);
    const step: EditorStep = {
      id,
      type,
      name: typeof input.name === 'string' && input.name ? input.name : nameOf(type),
      config: normalizeTarget({ ...((input.config as Payload | undefined) ?? {}) }, input),
      enabled: input.enabled !== false,
    };
    for (const branch of branchesOf(type)) {
      step[branch] = Array.isArray(input[branch]) ? (input[branch] as unknown[]).map(normalize) : [];
    }
    return step;
  };

  return raw.map(normalize);
}
