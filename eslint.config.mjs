import tseslint from '@typescript-eslint/eslint-plugin';
import tsparser from '@typescript-eslint/parser';
import eslintConfigPrettier from 'eslint-config-prettier';

export default [
  ...tseslint.configs['flat/recommended'],
  eslintConfigPrettier,
  {
    files: ['src/**/*.ts'],
    languageOptions: {
      parser: tsparser,
      ecmaVersion: 2022,
      sourceType: 'module',
    },
    plugins: {
      '@typescript-eslint': tseslint,
    },
    rules: {
      'no-unused-vars': 'off',
      '@typescript-eslint/no-unused-vars': ['warn', { argsIgnorePattern: '^_', varsIgnorePattern: '^_' }],
      '@typescript-eslint/no-explicit-any': 'off',
      '@typescript-eslint/no-require-imports': 'off',
      '@typescript-eslint/no-var-requires': 'off',
      'no-console': ['warn', { allow: ['error', 'warn', 'log'] }],
      'no-empty': ['error', { allowEmptyCatch: true }],
      'prefer-const': 'warn',
      'no-var': 'error',
      // AGENTS.md: every socket close goes through safeClose() (ws/close.ts).
      // `ws` throws a synchronous RangeError on a reason over 123 bytes, and
      // that throw escapes into a ws listener and takes the whole instance
      // down. The rule was written down and still got broken twice, so it is
      // enforced here — at commit time (lint-staged) and in CI.
      'no-restricted-syntax': [
        'error',
        {
          selector:
            "CallExpression > MemberExpression[object.type='Identifier'][object.name='ws'][property.type='Identifier'][property.name='close']",
          message:
            'Use safeClose(ws, code, reason) from ws/close.ts. A direct ws.close() can throw a synchronous RangeError and kill the process.',
        },
      ],
    },
  },
  {
    // safeClose is the single place that is allowed to call ws.close().
    files: ['src/ws/close.ts'],
    rules: {
      'no-restricted-syntax': 'off',
    },
  },
  {
    ignores: ['dist/', 'node_modules/', 'public/js/', 'data/', '.logs/'],
  },
];
