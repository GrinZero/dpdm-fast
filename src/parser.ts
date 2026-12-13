/*!
 * Copyright 2019 acrazing <joking.young@gmail.com>. All rights reserved.
 * @since 2019-07-17 18:45:32
 */

import fs from 'fs-extra';
import path from 'path';
import ts from 'typescript';
import { DependencyKind } from './consts';
import { Dependency, DependencyTree, ParseOptions } from './types';
import {
  createCachedSimpleResolver,
  globFiles,
  normalizeOptions,
  Resolver,
  shortenTree,
} from './utils';

const typescriptTransformOptions: ts.CompilerOptions = {
  target: ts.ScriptTarget.ESNext,
  module: ts.ModuleKind.ESNext,
  jsx: ts.JsxEmit.Preserve,
  isolatedModules: true,
};

interface TsConfigProject {
  dir: string;
  options: ts.CompilerOptions;
  host: ts.CompilerHost;
  resolutionCache: ts.ModuleResolutionCache;
}

function createCachedCompilerHost(options: ts.CompilerOptions): ts.CompilerHost {
  const baseHost = ts.createCompilerHost(options);
  const fileExistsCache = new Map<string, boolean>();
  const dirExistsCache = new Map<string, boolean>();
  const realpathCache = new Map<string, string>();
  const readFileCache = new Map<string, string | undefined>();

  const origFileExists = baseHost.fileExists.bind(baseHost);
  baseHost.fileExists = (fileName: string) => {
    const cached = fileExistsCache.get(fileName);
    if (cached !== void 0) {
      return cached;
    }
    const res = origFileExists(fileName);
    fileExistsCache.set(fileName, res);
    return res;
  };

  if (baseHost.directoryExists) {
    const origDirExists = baseHost.directoryExists.bind(baseHost);
    baseHost.directoryExists = (dirName: string) => {
      const cached = dirExistsCache.get(dirName);
      if (cached !== void 0) {
        return cached;
      }
      const res = origDirExists(dirName);
      dirExistsCache.set(dirName, res);
      return res;
    };
  }

  if (baseHost.realpath) {
    const origRealpath = baseHost.realpath.bind(baseHost);
    baseHost.realpath = (p: string) => {
      const cached = realpathCache.get(p);
      if (cached !== void 0) {
        return cached;
      }
      const res = origRealpath(p);
      realpathCache.set(p, res);
      return res;
    };
  }

  const origReadFile = baseHost.readFile.bind(baseHost);
  baseHost.readFile = (fileName: string) => {
    if (readFileCache.has(fileName)) {
      return readFileCache.get(fileName);
    }
    const res = origReadFile(fileName);
    readFileCache.set(fileName, res);
    return res;
  };

  return baseHost;
}

function readTsConfig(tsconfig: string): any {
  const result = ts.readConfigFile(tsconfig, ts.sys.readFile);
  if (result.error) {
    throw new Error(
      ts.flattenDiagnosticMessageText(result.error.messageText, '\n'),
    );
  }
  return result.config;
}

function parseTsConfigProject(tsconfig: string): TsConfigProject {
  const config = readTsConfig(tsconfig);
  const dir = path.dirname(tsconfig);
  const options = ts.parseJsonConfigFileContent(config, ts.sys, dir).options;
  const host = createCachedCompilerHost(options);
  const resolutionCache = ts.createModuleResolutionCache(
    dir,
    (s) => s,
    options,
  );
  return {
    dir,
    options,
    host,
    resolutionCache,
  };
}

function resolveReferenceTsConfig(base: string, referencePath: string): string {
  const target = path.resolve(base, referencePath);
  return path.extname(target) ? target : path.join(target, 'tsconfig.json');
}

function loadTsConfigProjects(tsconfig: string): TsConfigProject[] {
  const seen = new Set<string>();
  const projects: TsConfigProject[] = [];

  function visit(current: string) {
    const fullPath = path.resolve(current);
    if (seen.has(fullPath)) {
      return;
    }
    seen.add(fullPath);

    const config = readTsConfig(fullPath);
    projects.push(parseTsConfigProject(fullPath));

    for (const reference of config.references || []) {
      if (reference && typeof reference.path === 'string') {
        visit(resolveReferenceTsConfig(path.dirname(fullPath), reference.path));
      }
    }
  }

  visit(tsconfig);
  return projects;
}

function isInsidePath(parent: string, child: string): boolean {
  const relative = path.relative(parent, child);
  return relative === '' || (!!relative && !relative.startsWith('..'));
}

function findProjectForContext(
  projects: TsConfigProject[],
  context: string,
): TsConfigProject {
  let best = projects[0];
  let bestLen = -1;
  for (let i = 0; i < projects.length; i++) {
    const project = projects[i];
    if (project.dir.length > bestLen && isInsidePath(project.dir, context)) {
      best = project;
      bestLen = project.dir.length;
    }
  }
  return best;
}

function findNearestTsConfig(
  context: string,
  cache: Map<string, string | null>,
): string | null {
  let current = context;
  const visited: string[] = [];

  while (true) {
    const cached = cache.get(current);
    if (cached !== void 0) {
      for (let i = 0; i < visited.length; i++) {
        cache.set(visited[i], cached);
      }
      return cached;
    }
    visited.push(current);

    const tsconfig = path.join(current, 'tsconfig.json');
    try {
      if (fs.statSync(tsconfig).isFile()) {
        for (let i = 0; i < visited.length; i++) {
          cache.set(visited[i], tsconfig);
        }
        return tsconfig;
      }
    } catch {}

    const parent = path.dirname(current);
    if (parent === current) {
      for (let i = 0; i < visited.length; i++) {
        cache.set(visited[i], null);
      }
      return null;
    }
    current = parent;
  }
}

function createTsConfigResolver(
  options: ParseOptions,
  cachedSimple: Resolver,
): Resolver {
  const projectCache = new Map<string, TsConfigProject[]>();
  const nearestTsConfigCache = new Map<string, string | null>();
  const contextProjectCache = new Map<string, TsConfigProject | null>();
  const dirResolveCache = new Map<string, Map<string, string | null>>();

  function getProjectForContext(context: string): TsConfigProject | null {
    const cached = contextProjectCache.get(context);
    if (cached !== void 0) {
      return cached;
    }

    const tsconfig =
      options.tsconfig || findNearestTsConfig(context, nearestTsConfigCache);
    if (!tsconfig) {
      contextProjectCache.set(context, null);
      return null;
    }
    let projects = projectCache.get(tsconfig);
    if (!projects) {
      projects = loadTsConfigProjects(tsconfig);
      projectCache.set(tsconfig, projects);
    }
    const proj =
      projects.length > 0 ? findProjectForContext(projects, context) : null;
    contextProjectCache.set(context, proj);
    return proj;
  }

  return async (context, request, extensions) => {
    let reqMap = dirResolveCache.get(context);
    if (reqMap) {
      const hit = reqMap.get(request);
      if (hit !== void 0) {
        return hit;
      }
    } else {
      reqMap = new Map();
      dirResolveCache.set(context, reqMap);
    }

    let result: string | null;
    const project = getProjectForContext(context);
    if (project) {
      const module = ts.resolveModuleName(
        request,
        path.join(context, 'index.ts'),
        project.options,
        project.host,
        project.resolutionCache,
      ).resolvedModule;
      if (module && module.extension !== ts.Extension.Dts) {
        result = module.resolvedFileName;
      } else {
        const filename = await cachedSimple(context, request, extensions);
        if (filename === null && module) {
          result = await cachedSimple(
            context,
            module.resolvedFileName.slice(0, -ts.Extension.Dts.length),
            extensions,
          );
        } else {
          result = filename;
        }
      }
    } else {
      result = await cachedSimple(context, request, extensions);
    }

    reqMap.set(request, result);
    return result;
  };
}

function hasDpdmIgnoreLeadingComment(
  source: ts.SourceFile,
  node: ts.Node,
): boolean {
  return (
    ts
      .getLeadingCommentRanges(source.text, node.getFullStart())
      ?.some((comment) =>
        source.text.slice(comment.pos, comment.end).includes('@dpdm-ignore'),
      ) || false
  );
}

function findCommentTarget(node: ts.Node): ts.Node {
  if (!ts.isCallExpression(node)) {
    return node;
  }

  let current: ts.Node = node;
  while (current.parent && !ts.isSourceFile(current.parent)) {
    current = current.parent;
    if (ts.isStatement(current)) {
      return current;
    }
  }
  return node;
}

function isDpdmIgnored(
  source: ts.SourceFile,
  node: ts.Node,
  fileHasIgnore: boolean,
): boolean {
  if (!fileHasIgnore) {
    return false;
  }
  const commentTarget = findCommentTarget(node);
  return (
    hasDpdmIgnoreLeadingComment(source, node) ||
    (commentTarget !== node &&
      hasDpdmIgnoreLeadingComment(source, commentTarget))
  );
}

async function parseTreeRecursive(
  context: string,
  request: string,
  options: ParseOptions,
  output: DependencyTree,
  resolve: Resolver,
  jsExtSet: Set<string>,
): Promise<string | null> {
  const id = await resolve(context, request, options.extensions);
  if (!id || id in output) {
    return id;
  }
  if (!options.include.test(id) || options.exclude.test(id)) {
    output[id] = null;
    return id;
  }
  const ext = path.extname(id);
  if (!jsExtSet.has(ext)) {
    output[id] = [];
    return id;
  }
  options.onProgress('start', id);
  const dependencies: Dependency[] = (output[id] = []);
  const jobs: Promise<string | null>[] = [];
  const newContext = path.dirname(id);

  const code = await fs.readFile(id, 'utf8');
  if (
    !code.includes('import') &&
    !code.includes('export') &&
    !code.includes('require')
  ) {
    options.onProgress('end', id);
    return id;
  }

  const fileHasIgnore = code.includes('@dpdm-ignore');
  let source: ts.SourceFile | undefined;
  if (
    options.transform &&
    (ext === ts.Extension.Ts || ext === ts.Extension.Tsx)
  ) {
    ts.transpileModule(code, {
      compilerOptions: typescriptTransformOptions,
      transformers: {
        after: [() => (node) => (source = node)],
      },
    });
  } else {
    source = ts.createSourceFile(
      id,
      code,
      ts.ScriptTarget.Latest,
      fileHasIgnore,
      ts.ScriptKind.TSX,
    );
  }

  function nodeVisitor(node: ts.Node) {
    let newRequest: string;
    let kind: DependencyKind;
    if (ts.isImportDeclaration(node)) {
      newRequest = (node.moduleSpecifier as ts.StringLiteral).text;
      kind = DependencyKind.StaticImport;
    } else if (
      ts.isCallExpression(node) &&
      node.expression.kind === ts.SyntaxKind.ImportKeyword &&
      node.arguments.length === 1 &&
      ts.isStringLiteral(node.arguments[0]) &&
      !options.skipDynamicImports
    ) {
      newRequest = (node.arguments[0] as ts.StringLiteral).text;
      kind = DependencyKind.DynamicImport;
    } else if (
      ts.isCallExpression(node) &&
      ts.isIdentifier(node.expression) &&
      node.expression.escapedText === 'require' &&
      node.arguments.length === 1 &&
      ts.isStringLiteral(node.arguments[0])
    ) {
      newRequest = (node.arguments[0] as ts.StringLiteral).text;
      kind = DependencyKind.CommonJS;
    } else if (
      ts.isExportDeclaration(node) &&
      node.moduleSpecifier &&
      ts.isStringLiteral(node.moduleSpecifier)
    ) {
      newRequest = (node.moduleSpecifier as ts.StringLiteral).text;
      kind = DependencyKind.StaticExport;
    } else {
      ts.forEachChild(node, nodeVisitor);
      return;
    }
    if (isDpdmIgnored(source!, node, fileHasIgnore)) {
      return;
    }
    dependencies.push({
      issuer: id!,
      request: newRequest,
      kind: kind,
      id: null,
    });
    jobs.push(
      parseTreeRecursive(
        newContext,
        newRequest,
        options,
        output,
        resolve,
        jsExtSet,
      ),
    );
  }

  ts.forEachChild(source!, nodeVisitor);
  options.onProgress('end', id);
  const deps = await Promise.all(jobs);
  for (let i = 0; i < deps.length; i++) {
    dependencies[i].id = deps[i];
  }
  return id;
}

/**
 * @param entries - the entry glob list
 * @param options
 */
export async function parseDependencyTree(
  entries: string[] | string,
  options: Partial<ParseOptions>,
): Promise<DependencyTree> {
  if (!Array.isArray(entries)) {
    entries = [entries];
  }
  const output: DependencyTree = {};
  const fullOptions = normalizeOptions(options);
  const cachedSimple = createCachedSimpleResolver();
  const resolve = createTsConfigResolver(fullOptions, cachedSimple);
  const jsExtSet = new Set(fullOptions.js);

  await Promise.all(
    entries.map((entry) =>
      globFiles(entry, fullOptions.cwd).then((matches) =>
        Promise.all(
          matches.map((filename) =>
            parseTreeRecursive(
              fullOptions.cwd,
              path.resolve(fullOptions.cwd, filename),
              fullOptions,
              output,
              resolve,
              jsExtSet,
            ),
          ),
        ),
      ),
    ),
  );
  if (fullOptions.context) {
    return shortenTree(fullOptions.context, output);
  }
  return output;
}
