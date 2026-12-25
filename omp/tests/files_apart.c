// it uses a file: Every turn writes a line, and copies have no file to write to. In the end each line is there once.
#include "work.h"
#include <unistd.h>
#define N 600
double out[N];

static int by_size(const void *a, const void *b) { return *(int *)a - *(int *)b; }

int main(void) {
    char name[] = "/tmp/braid-files-XXXXXX";
    int file = mkstemp(name), seen[N + 1], count = 0;
    FILE *lines = fdopen(file, "w+");
    fprintf(lines, "%d\n", -1);
    #pragma omp parallel for schedule(dynamic)
    for (int i = 0; i < N; i++) {
        out[i] = work(i);
        fprintf(lines, "%d\n", i);
    }
    rewind(lines);
    while (count <= N && fscanf(lines, "%d", &seen[count]) == 1) count++;
    fclose(lines);
    unlink(name);
    qsort(seen, count, sizeof *seen, by_size);
    printf("%d %lx %lx\n", count, mix(0, seen, count * sizeof *seen), mix(0, out, sizeof out));
}
