import './side-effect';
import type { OnlyType } from './types';
import { type InlineType, runtimeValue } from './mixed';
import { UnusedType } from './type-only-usage';

export const used: OnlyType | InlineType | UnusedType = runtimeValue;
