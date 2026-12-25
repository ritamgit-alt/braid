// it uses a critical section: After much was split, and printed, and taken from the heap. All that is undone.
#include "work.h"
#define N 600
double out[N];

int main(void) {
    char *said = malloc(100);
    double best = 0;
    long parts = 0;
    strcpy(said, "before");
    #pragma omp parallel
    {
        #pragma omp for reduction(+ : parts)
        for (int i = 0; i < N; i++) out[i] += work(i), parts += i;
        #pragma omp single
        {
            char *longer = malloc(1000);
            snprintf(longer, 1000, "%s and after", said);
            free(said);
            said = longer;
            printf("the first loop is done, %ld\n", parts);
            fprintf(stderr, "that goes to stderr\n");
        }
        #pragma omp for schedule(dynamic)
        for (int i = 0; i < N; i++) {
            double x = work(i) + out[i];
            #pragma omp critical
            best = fmax(best, x);
        }
    }
    printf("%s %.17g %lx\n", said, best, mix(0, out, sizeof out));
    free(said);
}
