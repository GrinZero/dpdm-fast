import { helper as h } from './helper';
import DefaultVal from './default-mod';

const wrapped = h;
export const result = wrapped;
export { DefaultVal };
export * from './reexport';
export async function loadLazy() {
  return import('./lazy');
}
