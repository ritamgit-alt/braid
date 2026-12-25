// split: Files that are used at the end of each thread's part, where one can be at home for that.
#include "work.h"
#include <unistd.h>
#define N 600
double out[N];

int main(void) {
    char name[] = "/tmp/braid-files-XXXXXX";
    int file = mkstemp(name);
    FILE *lines = fdopen(file, "w+");
    long sum = 0, count = 0, i;
    #pragma omp parallel
    {
        long mine = 0;
        #pragma omp for nowait
        for (int i = 0; i < N; i++) out[i] = work(i), mine += i;
        #pragma omp critical
        fprintf(lines, "%ld\n", mine);
        #pragma omp barrier
        #pragma omp for
        for (int i = 0; i < N; i++) out[i] += work(i);
    }
    rewind(lines);
    while (fscanf(lines, "%ld", &i) == 1) sum += i, count++;
    fclose(lines);
    unlink(name);
    printf("%ld %d %lx\n", sum, count > 0, mix(0, out, sizeof out));
}
