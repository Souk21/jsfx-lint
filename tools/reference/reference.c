/* Compiles the sections of an effect like the official implementation, without running them.
 * Used by src/reference_tests.rs, to compare the result with the one of the linter.
 *
 * Usage: reference <functions> <section>...
 *   functions: file with the name of a builtin function on each line. They are stubs that accept any number of parameters.
 *   section: file with the code of a section, in the order in which JSFX compiles them. The ones of @init end with
 *            `_init.eel`.
 *
 * Writes `variable <name>` for each variable, and `string <name>` for each named string, or `error <message>`.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "ns-eel.h"

void NSEEL_HOSTSTUB_EnterMutex() {}
void NSEEL_HOSTSTUB_LeaveMutex() {}

static EEL_F stub(void *ctx, INT_PTR count, EEL_F **params) { return 0; }

static EEL_F on_string(void *ctx, struct eelStringSegmentRec *list) { return 1; }

static EEL_F on_named_string(void *ctx, const char *name)
{
  printf("string %s\n", name);
  return 2;
}

static int print_variable(const char *name, EEL_F *value, void *ctx)
{
  printf("variable %s\n", name);
  return 1;
}

static char *read_file(const char *path)
{
  FILE *file = fopen(path, "rb");
  if (!file) return NULL;
  fseek(file, 0, SEEK_END);
  long size = ftell(file);
  rewind(file);
  char *content = malloc(size + 1);
  size = fread(content, 1, size, file);
  content[size] = 0;
  fclose(file);
  return content;
}

int main(int argc, char **argv)
{
  if (argc < 2) return 1;
  NSEEL_init();
  char *functions = read_file(argv[1]);
  if (!functions) return 1;
  for (char *name = strtok(functions, "\n"); name; name = strtok(NULL, "\n"))
  {
    /* `#a = "b"` and `#a += "b"` call them, and need the exact number of parameters */
    int is_exact = !strcmp(name, "strcpy") || !strcmp(name, "strcat");
    NSEEL_addfunc_varparm_ex(name, is_exact ? 2 : 0, is_exact, NULL, stub, NULL);
  }

  NSEEL_VMCTX vm = NSEEL_VM_alloc();
  NSEEL_VM_SetStringFunc(vm, on_string, on_named_string);
  for (int i = 2; i < argc; i++)
  {
    char *code = read_file(argv[i]);
    if (!code) return 1;
    int flags = strstr(argv[i], "_init.eel") ? NSEEL_CODE_COMPILE_FLAG_COMMONFUNCS : 0;
    NSEEL_CODEHANDLE handle = NSEEL_code_compile_ex(vm, code, 0, flags);
    const char *error = NSEEL_code_getcodeerror(vm);
    if (!handle && error && *error) printf("error %s\n", error);
  }
  NSEEL_VM_enumallvars(vm, print_variable, NULL);
  fflush(stdout);
  /* Nothing to clean up */
  _exit(0);
}
