// Compiles the shaders of GPUI into the files that its build script wants in
// GPUI_SHADERS_DIR: compile.exe shaders.hlsl FOLDER
#include <windows.h>
#include <d3dcompiler.h>
#include <stdio.h>

static const char *MODULES[] = {
    "quad",      "opaque_quad",       "shadow",           "path_tile",
    "underline", "monochrome_sprite", "subpixel_sprite", "polychrome_sprite",
};
static const char *STAGES[][3] = {
    {"vertex", "vs", "vs_4_1"},
    {"fragment", "ps", "ps_4_1"},
};

int main(int count, char **args) {
    static char source[1 << 20];
    if (count != 3) return 2;
    FILE *file = fopen(args[1], "rb");
    if (!file) return 1;
    size_t size = fread(source, 1, sizeof source, file);
    fclose(file);
    int failed = 0;
    for (int m = 0; m < 8; m++) {
        for (int s = 0; s < 2; s++) {
            char entry[64], path[1024];
            ID3DBlob *code = NULL, *errors = NULL;
            snprintf(entry, sizeof entry, "%s_%s", MODULES[m], STAGES[s][0]);
            HRESULT result = D3DCompile(source, size, "shaders.hlsl", NULL, NULL, entry,
                                        STAGES[s][2], D3DCOMPILE_OPTIMIZATION_LEVEL3, 0,
                                        &code, &errors);
            if (FAILED(result)) {
                fprintf(stderr, "%s: %08lx %s\n", entry, result,
                        errors ? (char *)errors->lpVtbl->GetBufferPointer(errors) : "");
                failed = 1;
                continue;
            }
            snprintf(path, sizeof path, "%s/%s_%s.cso", args[2], MODULES[m], STAGES[s][1]);
            file = fopen(path, "wb");
            if (!file) return 1;
            fwrite(code->lpVtbl->GetBufferPointer(code), 1, code->lpVtbl->GetBufferSize(code), file);
            fclose(file);
        }
    }
    return failed;
}
