/******************************************
Copyright (C) 2023 Kenji Hashimoto

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
***********************************************/

#include "TreeDecomposition.hpp"

#include <cassert>
#include <iostream>
#include "treedecomp_defs.hpp"
#include "time_mem.hpp"
using namespace TWD;
using std::cout;
using std::endl;


TreeDecomposition::TreeDecomposition() : tw(0), gnodes(0), cent(-1) {
  start_time = cpu_time();
}

Graph::Graph(int vars)
{
  clear();
  init(vars);
}

void Graph::init(int n)
{
  nodes = n;

  adj_list.clear();
  adj_list.resize(nodes, {});
}
void Graph::clear()
{
  nodes = 0;
  edges = 0;
  adj_list.clear();
}

void Graph::addEdge(int v1, int v2)
{
  SLOW_DEBUG_DO(assert(v1 >= 0 && v1 < nodes));
  SLOW_DEBUG_DO(assert(v2 >= 0 && v2 < nodes));
  adj_list[v1].push_back(v2);
  adj_list[v2].push_back(v1);
  edges++;
}

const vector<vector<int>>& Graph::get_adj_list() const {
  return adj_list;
}

int TreeDecomposition::centroid(int verb) {
  sortBags();

  cent = -1;
  findCentroid(0, -1, cent);
  assert(cent != -1);
  if (verb >= 1) cout << "c o [td] centroid bag id: " << cent << " bag size: " << bags[cent].size() << endl;
  return cent;
}

bool TreeDecomposition::inBag(int v, int x) const {
  SLOW_DEBUG_DO(assert(std::is_sorted(bags[v].begin(), bags[v].end())));
  return std::binary_search(bags[v].begin(), bags[v].end(), x);
}

int TreeDecomposition::findCentroid(int v, int parent, int &centroid) const {
  int intros = 0;
  for (auto ch : Neighbors(v)) {
    if (ch == parent) continue;
    intros += findCentroid(ch, v, centroid);
    if (centroid != -1) return intros;
  }

  for (auto x : bags[v])
    if (parent == -1 || !inBag(parent, x)) intros++;

  if (intros >= gnodes / 2) centroid = v;
  return intros;
}

vector<int> TreeDecomposition::distanceFromCentroid() {
  if (cent == -1) centroid();

  vector<int> distance(gnodes, -1);
  computeDistance(cent, -1, 0, distance);
  return distance;
}

void TreeDecomposition::computeDistance(int v, int parent, int depth, vector<int>& distance)
{
  bool BagHasNewVar = false;

  for (auto x : bags[v]) {
    if (parent == -1 || distance[x] == -1) {
      distance[x] = depth;
      BagHasNewVar = true;
    }
  }

  int d = BagHasNewVar ? depth+1 : depth;

  for (auto ch : Neighbors(v)) {
    if (ch == parent) continue;
    computeDistance(ch, v, d, distance);
  }
}
