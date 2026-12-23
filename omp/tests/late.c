// it uses a lock: The same, but it shows only when the copies are at work. All they did is undone.
#include "work.h"
#define N 600
double out[N];

int main(void) {
    omp_lock_t lock;
    omp_init_lock(&lock);
    long odd = 0;
    char *name = malloc(100);
    strcpy(name, "before");
    #pragma omp parallel for schedule(dynamic)
    for (int i = 0; i < N; i++) {
        out[i] += work(i);
        if (i == 0 || i == N / 2) {
            char *longer = malloc(1000);
            snprintf(longer, 1000, "%s, and once more", name);
            free(name);
            name = longer;
        }
        if (i > N / 2) {
            omp_set_lock(&lock);
            odd += i & 1;
            omp_unset_lock(&lock);
        }
    }
    printf("%ld %s %lx\n", odd, name, mix(0, out, sizeof out));
}
