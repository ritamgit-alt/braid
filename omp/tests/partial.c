// split: Every thread collects something of its own, and puts it to that of all in the end.
#include "work.h"
#include <pthread.h>
#define N 600
typedef struct Item { struct Item *next; int i; double x; } Item;

static int by_number(const void *a, const void *b) { return (*(Item **)a)->i - (*(Item **)b)->i; }

int main(void) {
    Item *all = NULL, *sorted[N];
    long count = 0, locked = 0, guarded = 0;
    pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
    omp_lock_t lock;
    omp_init_lock(&lock);
    #pragma omp parallel
    {
        Item *mine = NULL;
        long found = 0;
        #pragma omp for nowait
        for (int i = 0; i < N; i++) {
            double x = work(i);
            if (i % 3 == 0) continue;
            Item *item = malloc(sizeof *item);
            *item = (Item){mine, i, x};
            mine = item, found++;
        }
        #pragma omp critical(items)
        {
            Item **end = &mine;
            while (*end) end = &(*end)->next;
            *end = all, all = mine;
            count += found;
        }
        omp_set_lock(&lock);
        locked += found;
        omp_unset_lock(&lock);
        pthread_mutex_lock(&mutex);
        guarded += found;
        pthread_mutex_unlock(&mutex);
    }
    int n = 0;
    for (Item *item = all; item; item = item->next) sorted[n++] = item;
    qsort(sorted, n, sizeof *sorted, by_number);
    unsigned long hash = 0;
    for (int i = 0; i < n; i++) hash = mix(hash, &sorted[i]->i, sizeof(int)), hash = mix(hash, &sorted[i]->x, 8);
    printf("%d %ld %ld %ld %lx\n", n, count, locked, guarded, hash);
}
