//! PACE text: the `.gr` graph format every treewidth solver reads and the `.td`
//! decomposition format they write.
//!
//! Both formats number vertices and bags from 1; everything stored in this
//! crate is 0-based. A `.td`'s bag vertices are bounded by the vertex count its
//! solution line declares.

use std::io::{self, Write};

use crate::decomposition::{TdBag, TreeDecomposition};
use crate::error::Error;
use crate::graph::{CanonicalEdges, Graph};

impl Graph {
    /// Render as a PACE `.gr` graph (1-indexed vertices).
    pub fn to_gr(&self) -> String {
        let mut out = Vec::with_capacity(self.edges.len().saturating_mul(12).saturating_add(32));
        out.extend_from_slice(b"p tw ");
        push_decimal(&mut out, self.num_vertices as usize);
        out.push(b' ');
        push_decimal(&mut out, self.edges.len());
        out.push(b'\n');
        for &(u, v) in &self.edges {
            push_decimal(&mut out, u as usize + 1);
            out.push(b' ');
            push_decimal(&mut out, v as usize + 1);
            out.push(b'\n');
        }
        String::from_utf8(out).expect("PACE output contains only ASCII")
    }

    /// Read a PACE `.gr` graph. Self-loops are dropped and repeated edges kept
    /// once, so the edge count the problem line declares may exceed
    /// `edges.len()`.
    ///
    /// # Errors
    ///
    /// [`Error::Parse`] naming a malformed problem or edge line, an unparseable
    /// id, a vertex id outside the range the problem line declares, or a
    /// mismatch between the declared and actual edge-line counts, or a missing
    /// problem line.
    pub fn from_gr(text: &str) -> Result<Self, Error> {
        let mut num_vertices: Option<u32> = None;
        let mut declared_edge_lines = 0u64;
        let mut num_edge_lines = 0u64;
        let mut edges = CanonicalEdges::with_capacity(0);
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('c') {
                continue;
            }
            let mut tokens = line.split_whitespace();
            let first = tokens.next().expect("a nonempty line has a token");
            if first == "p" {
                // "p tw <num_vertices> <num_edges>"
                if num_vertices.is_some() {
                    return Err(Error::Parse(format!("more than one problem line: {line}")));
                }
                let format = tokens.next();
                let vertices = tokens.next();
                let edge_lines = tokens.next();
                let (Some(vertices), Some(edge_lines)) = (vertices, edge_lines) else {
                    return Err(Error::Parse(format!("malformed problem line: {line}")));
                };
                if format != Some("tw") || tokens.next().is_some() {
                    return Err(Error::Parse(format!("malformed problem line: {line}")));
                }
                num_vertices = Some(parse_count("vertex count", vertices)?);
                declared_edge_lines = parse_count("edge count", edge_lines)?;
                edges.reserve(declared_edge_lines.min(text.len() as u64 / 4) as usize);
                continue;
            }
            let Some(n) = num_vertices else {
                return Err(Error::Parse(format!(
                    "edge line before the problem line: {line}"
                )));
            };
            let Some(second) = tokens.next() else {
                return Err(Error::Parse(format!("malformed edge line: {line}")));
            };
            if tokens.next().is_some() {
                return Err(Error::Parse(format!("malformed edge line: {line}")));
            }
            let u: u32 = parse_zero_based("vertex", "vertex id", first, u64::from(n))?;
            let v: u32 = parse_zero_based("vertex", "vertex id", second, u64::from(n))?;
            num_edge_lines += 1;
            edges.push(u, v);
        }
        let Some(num_vertices) = num_vertices else {
            return Err(Error::Parse("no problem line".into()));
        };
        if num_edge_lines != declared_edge_lines {
            return Err(Error::Parse(format!(
                "the problem line declares {declared_edge_lines} edge lines but the file contains \
                 {num_edge_lines}"
            )));
        }
        Ok(Graph {
            num_vertices,
            edges: edges.finish(),
        })
    }
}

fn push_decimal(buffer: &mut Vec<u8>, mut value: usize) {
    let start = buffer.len();
    loop {
        buffer.push(b'0' + (value % 10) as u8);
        value /= 10;
        if value == 0 {
            break;
        }
    }
    buffer[start..].reverse();
}

fn write_line(out: &mut impl Write, buffer: &mut Vec<u8>) -> io::Result<()> {
    buffer.push(b'\n');
    out.write_all(buffer)?;
    buffer.clear();
    Ok(())
}

fn write_pair_line(
    out: &mut impl Write,
    buffer: &mut Vec<u8>,
    left: usize,
    right: usize,
) -> io::Result<()> {
    push_decimal(buffer, left);
    buffer.push(b' ');
    push_decimal(buffer, right);
    write_line(out, buffer)
}

impl TreeDecomposition {
    /// Write this decomposition in PACE `.td` format.
    ///
    /// A decomposition forest is connected between component roots for the
    /// PACE format; an empty decomposition is written as one empty bag.
    ///
    /// # Errors
    ///
    /// Returns an I/O error from `out`.
    pub fn write_td(&self, mut out: impl Write) -> io::Result<()> {
        let mut line = Vec::with_capacity(128);
        if self.bags.is_empty() {
            line.extend_from_slice(b"s td 1 0 ");
            push_decimal(&mut line, self.num_vertices as usize);
            write_line(&mut out, &mut line)?;
            line.extend_from_slice(b"b 1");
            write_line(&mut out, &mut line)?;
            return Ok(());
        }
        let max_bag = self
            .bags
            .iter()
            .map(|b| b.vertices.len())
            .max()
            .unwrap_or(0);
        line.extend_from_slice(b"s td ");
        push_decimal(&mut line, self.bags.len());
        line.push(b' ');
        push_decimal(&mut line, max_bag);
        line.push(b' ');
        push_decimal(&mut line, self.num_vertices as usize);
        write_line(&mut out, &mut line)?;
        for (bag_id, bag) in self.bags.iter().enumerate() {
            line.extend_from_slice(b"b ");
            push_decimal(&mut line, bag_id + 1);
            for &v in &bag.vertices {
                line.push(b' ');
                push_decimal(&mut line, v as usize + 1);
            }
            write_line(&mut out, &mut line)?;
        }
        let mut written_edges = 0usize;
        for (i, nbs) in self.adj.iter().enumerate() {
            for &j in nbs {
                if i < j {
                    write_pair_line(&mut out, &mut line, i + 1, j + 1)?;
                    written_edges += 1;
                }
            }
        }
        if written_edges + 1 == self.bags.len() {
            debug_assert_eq!(
                self.rooted_forest([])
                    .expect("an empty root list names no bag out of range")
                    .component_roots()
                    .len(),
                1,
                "an acyclic bag forest with bags.len() - 1 edges is one tree",
            );
        } else {
            let forest = self
                .rooted_forest([])
                .expect("an empty root list names no bag out of range");
            for roots in forest.component_roots().windows(2) {
                write_pair_line(&mut out, &mut line, roots[0] + 1, roots[1] + 1)?;
            }
        }
        Ok(())
    }

    /// Render as a PACE `.td` decomposition (1-indexed bags and vertices).
    /// A decomposition forest is connected between component roots for the
    /// PACE format; an empty decomposition is written as one empty bag.
    pub fn to_td(&self) -> String {
        let estimated = self
            .total_bag_size()
            .saturating_mul(6)
            .saturating_add(self.bags.len().saturating_mul(12))
            .saturating_add(32);
        let mut out = Vec::with_capacity(estimated);
        self.write_td(&mut out)
            .expect("writing a tree decomposition into memory cannot fail");
        String::from_utf8(out).expect("PACE output contains only ASCII")
    }

    /// Read a PACE `.td` decomposition — a treewidth solver's output.
    ///
    /// # Errors
    ///
    /// [`Error::Parse`] describing what is wrong with `text`: a malformed
    /// solution or bag line, an unparseable id, a bag or vertex id outside the
    /// range the solution line declares, a bag list that does not define each
    /// declared bag exactly once, a maximum-bag-size mismatch, a bag graph that
    /// is not one tree, a missing declared vertex, a failed running-intersection
    /// check, or no bags at all.
    pub fn from_td(text: &str) -> Result<Self, Error> {
        let mut bags: Vec<(usize, TdBag)> = Vec::new();
        let mut adj: Vec<Vec<usize>> = Vec::new();
        let mut num_bags = 0usize;
        let mut declared_max_bag_size = 0u64;
        let mut declared_vertices = 0u32;
        let mut saw_solution_line = false;
        // One buffer for every line's tokens: a decomposition of a large graph
        // runs to hundreds of thousands of bag lines, and collecting each
        // line's tokens into a vector of its own is an allocation apiece.
        let mut tokens: Vec<&str> = Vec::new();

        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('c') {
                continue;
            }
            tokens.clear();
            tokens.extend(line.split_whitespace());
            match tokens[0] {
                "s" => {
                    let (bags_cap, max_bag, verts) =
                        parse_solution_line(line, &tokens, text.len(), saw_solution_line)?;
                    num_bags = bags_cap;
                    declared_max_bag_size = max_bag;
                    declared_vertices = verts;
                    bags = Vec::with_capacity(num_bags.min(text.len() / 4));
                    adj = vec![Vec::new(); num_bags];
                    saw_solution_line = true;
                }
                "b" => {
                    bags.push(parse_bag_line(
                        line,
                        &tokens,
                        saw_solution_line,
                        num_bags,
                        declared_vertices,
                    )?);
                }
                _ => {
                    parse_tree_edge_line(line, &tokens, saw_solution_line, num_bags, &mut adj)?;
                }
            }
        }

        finish_parsed_td(
            bags,
            adj,
            num_bags,
            declared_max_bag_size,
            declared_vertices,
            saw_solution_line,
        )
    }
}

fn finish_parsed_td(
    mut bags: Vec<(usize, TdBag)>,
    adj: Vec<Vec<usize>>,
    num_bags: usize,
    declared_max_bag_size: u64,
    declared_vertices: u32,
    saw_solution_line: bool,
) -> Result<TreeDecomposition, Error> {
    if !saw_solution_line {
        return Err(Error::Parse(
            "no solution line in tree decomposition output".into(),
        ));
    }
    if bags.is_empty() {
        return Err(Error::Parse(
            "no bags found in tree decomposition output".into(),
        ));
    }

    if !bags.windows(2).all(|pair| pair[0].0 < pair[1].0) {
        bags.sort_by_key(|(bag_id, _)| *bag_id);
    }
    check_parsed_td(&bags, &adj, num_bags, declared_max_bag_size)?;

    let decomposition = TreeDecomposition::from_parts(
        declared_vertices,
        bags.into_iter().map(|(_, bag)| bag).collect(),
        adj,
    );
    // The input graph is not available yet, but an edgeless graph over the
    // declared vertex universe checks every decomposition invariant except
    // coverage of the eventual graph's edges.
    decomposition
        .validate(&Graph::new(declared_vertices, []))
        .map_err(|error| Error::Parse(error.to_string()))?;
    Ok(decomposition)
}

fn parse_tree_edge_line(
    line: &str,
    tokens: &[&str],
    saw_solution_line: bool,
    num_bags: usize,
    adj: &mut [Vec<usize>],
) -> Result<(), Error> {
    // Tree edge: two bare integers "<bag_id1> <bag_id2>".
    if !saw_solution_line {
        return Err(Error::Parse(format!(
            "tree edge before the solution line: {line}"
        )));
    }
    if tokens.len() != 2 {
        return Err(Error::Parse(format!("malformed tree edge: {line}")));
    }
    let a: usize = parse_zero_based("bag id", "bag id", tokens[0], num_bags as u64)?;
    let b: usize = parse_zero_based("bag id", "bag id", tokens[1], num_bags as u64)?;
    if a == b {
        return Err(Error::Parse(format!(
            "bag {} is adjacent to itself in the bag tree: {line}",
            a + 1
        )));
    }
    adj[a].push(b);
    adj[b].push(a);
    Ok(())
}

fn parse_solution_line(
    line: &str,
    tokens: &[&str],
    text_len: usize,
    saw_solution_line: bool,
) -> Result<(usize, u64, u32), Error> {
    // "s td <num_bags> <max_bag_size> <num_vertices>" — the
    // counts every id below is checked against.
    if saw_solution_line {
        return Err(Error::Parse(format!("more than one solution line: {line}")));
    }
    if tokens.len() != 5 || tokens[1] != "td" {
        return Err(Error::Parse(format!("malformed solution line: {line}")));
    }
    // Every count in the file is read as `u64`, whatever it
    // is checked against. Parsing straight into `usize` would
    // reject a header wider than the target's pointer with the
    // parser's overflow message on a 32-bit build and with the
    // check's own message on a 64-bit one.
    let declared_bags: u64 = parse_count("bag count", tokens[2])?;
    let declared_max_bag_size: u64 = parse_count("maximum bag size", tokens[3])?;
    let declared_vertices: u32 = parse_count("vertex count", tokens[4])?;
    // Every declared bag needs its own "b" line, which is
    // four bytes at least, and every declared vertex has to
    // appear in one of them, which is two, so a count wider
    // than that cannot be met. Rejecting it here keeps the
    // allocations below sized by the file rather than by a
    // number an ill-formed header asked for: `adj` alone is 24
    // bytes a bag.
    if declared_bags > text_len.div_ceil(4) as u64 {
        return Err(Error::Parse(format!(
            "the solution line declares {declared_bags} bags, more than the \
             {text_len} bytes of input can define"
        )));
    }
    if u64::from(declared_vertices) > text_len.div_ceil(2) as u64 {
        return Err(Error::Parse(format!(
            "the solution line declares {declared_vertices} vertices, more than \
             the {text_len} bytes of input can list"
        )));
    }
    Ok((
        declared_bags as usize,
        declared_max_bag_size,
        declared_vertices,
    ))
}

fn parse_bag_line(
    line: &str,
    tokens: &[&str],
    saw_solution_line: bool,
    num_bags: usize,
    declared_vertices: u32,
) -> Result<(usize, TdBag), Error> {
    // "b <bag_id> <v1> <v2> ..."
    if tokens.len() < 2 {
        return Err(Error::Parse(format!("malformed bag line: {line}")));
    }
    if !saw_solution_line {
        return Err(Error::Parse(format!(
            "bag line before the solution line: {line}"
        )));
    }
    let bag_id = parse_zero_based("bag id", "bag id", tokens[1], num_bags as u64)?;
    let vertices: Vec<u32> = tokens[2..]
        .iter()
        .map(|t| parse_zero_based("vertex", "vertex id", t, u64::from(declared_vertices)))
        .collect::<Result<_, Error>>()?;
    let bag = TdBag::new(vertices);
    if let Some(vertex) = bag
        .vertices
        .windows(2)
        .find_map(|pair| (pair[0] == pair[1]).then_some(pair[0]))
    {
        return Err(Error::Parse(format!(
            "bag {} contains vertex {} more than once",
            bag_id + 1,
            vertex + 1
        )));
    }
    Ok((bag_id, bag))
}

fn check_parsed_td(
    bags: &[(usize, TdBag)],
    adj: &[Vec<usize>],
    num_bags: usize,
    declared_max_bag_size: u64,
) -> Result<(), Error> {
    // `adj` is sized from the solution line and `bags` from the bag lines,
    // so the two are co-indexed only when the file defines each declared
    // bag exactly once.
    if bags.len() != num_bags {
        return Err(Error::Parse(format!(
            "the solution line declares {num_bags} bags but the file defines {}",
            bags.len()
        )));
    }
    if let Some(bag_id) = bags
        .windows(2)
        .find_map(|pair| (pair[0].0 == pair[1].0).then_some(pair[0].0))
    {
        return Err(Error::Parse(format!(
            "bag {} is defined more than once; each of the {num_bags} declared bags is \
             defined once",
            bag_id + 1
        )));
    }
    debug_assert!(
        bags.iter()
            .enumerate()
            .all(|(position, (bag_id, _))| *bag_id == position),
        "num_bags distinct sorted ids in 0..num_bags must equal 0..num_bags"
    );
    let actual_max_bag_size = bags
        .iter()
        .map(|(_, bag)| bag.vertices.len())
        .max()
        .unwrap_or(0);
    if actual_max_bag_size as u64 != declared_max_bag_size {
        return Err(Error::Parse(format!(
            "the solution line declares maximum bag size {declared_max_bag_size} but the \
             largest bag contains {actual_max_bag_size} vertices"
        )));
    }
    let num_tree_edges = adj.iter().map(Vec::len).sum::<usize>() / 2;
    let expected_tree_edges = num_bags - 1;
    if num_tree_edges != expected_tree_edges {
        return Err(Error::Parse(format!(
            "the bag tree has {num_tree_edges} edges; a tree on {num_bags} bags has \
             {expected_tree_edges}"
        )));
    }
    check_bag_tree_connectivity(adj, num_bags)
}

fn check_bag_tree_connectivity(adj: &[Vec<usize>], num_bags: usize) -> Result<(), Error> {
    let mut seen = vec![false; num_bags];
    seen[0] = true;
    let mut stack = vec![0usize];
    while let Some(bag) = stack.pop() {
        for &neighbour in &adj[bag] {
            if !seen[neighbour] {
                seen[neighbour] = true;
                stack.push(neighbour);
            }
        }
    }
    if let Some(disconnected) = seen.iter().position(|&reached| !reached) {
        return Err(Error::Parse(format!(
            "bag {} is not connected to the bag tree rooted at 1",
            disconnected + 1
        )));
    }
    Ok(())
}

fn parse_count<T: std::str::FromStr<Err = std::num::ParseIntError>>(
    what: &str,
    token: &str,
) -> Result<T, Error> {
    token
        .parse::<T>()
        .map_err(|error| Error::Parse(format!("invalid {what} {token:?}: {error}")))
}

/// Ids are written 1-based and stored 0-based, so `0` is not an id at all;
/// `limit` is the count the problem or solution line declared.
fn parse_zero_based<T: TryFrom<u64>>(
    what: &str,
    count_what: &str,
    token: &str,
    limit: u64,
) -> Result<T, Error> {
    let id: u64 = parse_count(count_what, token)?;
    if id == 0 {
        return Err(Error::Parse(format!(
            "{what} 0 is out of range; ids are 1-based"
        )));
    }
    if id > limit {
        return Err(Error::Parse(format!(
            "{what} {id} is out of range; the header line declares {limit}"
        )));
    }
    T::try_from(id - 1).map_err(|_| Error::Parse(format!("{what} {id} does not fit")))
}
