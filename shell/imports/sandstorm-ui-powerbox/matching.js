// PowerboxDescriptor in powerbox.capnp. A descriptor is a conjunction of
// tags. Repeated IDs are allowed, so look for a witness for each query tag.
function covers(required, available, valueMatches) {
  return (required.tags || []).every(tag => (available.tags || []).some(other =>
    tag.id === other.id && valueMatches(tag.value, other.value)));
}

// Matching is symmetric for null pointers, but specificity is directional.
// Compare opaque non-null constraints by their encoded bytes. Distinct
// encodings are incomparable here, even when nested wildcards overlap.
function allows(broad, narrow) {
  return broad == null || (narrow != null && Buffer.from(broad).equals(Buffer.from(narrow)));
}

function broaderQuery(broad, narrow) {
  return covers(broad, narrow, allows);
}

// A provision with extra tags can satisfy more queries. Every tag in
// the narrower provision must also be available in the broader one.
function broaderProvision(broad, narrow) {
  return covers(narrow, broad, (a, b) => allows(b, a));
}

function mostSpecific(descriptors, broader) {
  return descriptors.filter(a => !descriptors.some(b =>
    a !== b && broader(a, b) && !broader(b, a)));
}

export function selectedQueries(matchingQueries) {
  const best = mostSpecific(matchingQueries, broaderQuery);
  const preferred = best.filter(d => d.quality === "preferred");
  return preferred.length ? preferred : best.filter(d => d.quality !== "unacceptable");
}

export function hostedQuality(queries, provisions, valueMatches) {
  // First resolve competing provisions for each query, then competing
  // queries for each provision. Only a requester can promote an option.
  const matched = new Map();
  for (const query of queries) {
    const candidates = provisions.filter(p =>
      covers(query, p, (a, b) => a == null || b == null || valueMatches(a, b)));
    for (const provision of mostSpecific(candidates, broaderProvision)) {
      if (provision.quality === "unacceptable") continue;
      if (!matched.has(provision)) matched.set(provision, []);
      matched.get(provision).push(query);
    }
  }

  let quality;
  for (const matches of matched.values()) {
    const selected = selectedQueries(matches);
    if (selected.length > 0) {
      if (selected[0].quality === "preferred") return "preferred";
      quality = "acceptable";
    }
  }
  return quality;
}
