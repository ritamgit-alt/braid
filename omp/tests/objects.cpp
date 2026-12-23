// split: C++ with its containers, as many programs are written today.
#include "work.h"
#include <iostream>
#include <map>
#include <string>
#include <vector>

int main() {
    const int n = 600;
    std::vector<std::vector<double>> rows(n);
    std::vector<std::map<int, std::string>> maps(n);
    std::string all(n, '.');
#pragma omp parallel for schedule(dynamic, 1)
    for (int i = 0; i < n; i++) {
        for (int k = 0; k < i % 7 + 1; k++) rows[i].push_back(work(i * k) / (k + 1));
        maps[i][i % 13] = std::to_string(rows[i].back());
        all[i] = 'a' + i % 26;
    }
    unsigned long hash = 0;
    for (auto &row : rows) hash = mix(hash, row.data(), row.size() * 8), row.push_back(1);
    for (auto &one : maps) for (auto &[key, text] : one) hash = mix(hash, text.data(), text.size()) + key;
    rows.clear();
    maps.clear();
    std::cout << all.substr(0, 40) << " " << std::hex << hash << std::endl;
}
