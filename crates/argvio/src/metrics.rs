//! Vendor-defined product metrics: counters, durations and per-run values.
//!
//! # WARNING: names, labels, keys and values are sent as-is
//!
//! All of these are accepted at **every** tier, including
//! [`Tier::Anonymous`](crate::Tier::Anonymous), so they are also reported from
//! CI and from users who granted no consent. Names, labels, dimension keys and
//! dimension values must be fixed identifiers chosen in code (`"openapi.scheme"`,
//! `"bearer"`, a severity, a check ID), **never user input, file paths, host
//! names, URLs, tokens or anything derived from them.** This SDK does not
//! scrub them: it only drops a call whose name, label, key or value doesn't
//! match `^[a-z0-9][a-z0-9._-]*$` or is longer than 64 bytes.

use std::time::Duration;

use opentelemetry::KeyValue;

use crate::client::{Client, Core};
use crate::taxonomy::*;
use crate::tier::Tier;

/// The unit of a per-run [`ValueHandle`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    /// A plain count (the default).
    #[default]
    Count,
    /// Bytes.
    Bytes,
    /// A percentage.
    Percent,
}

impl Unit {
    /// The wire value sent as `cli.value.unit`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Unit::Count => "1",
            Unit::Bytes => "By",
            Unit::Percent => "%",
        }
    }
}

/// Options for a [`CounterHandle`], [`DurationHandle`] or [`ValueHandle`].
#[derive(Clone, Debug, Default)]
pub struct MetricOptions {
    dims: Vec<String>,
    unit: Unit,
}

impl MetricOptions {
    /// Empty options: no dimensions, unit [`Unit::Count`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares the dimension keys, in the order the handle's calls pass their
    /// values: `dims(["severity", "check"])` then `add(1, &["high", "bola"])`.
    /// Each key is sent as a `cli.dim.<key>` attribute, so it follows the same
    /// rules as a counter name. A handle with more than [`MAX_DIMS`] keys, an
    /// invalid key or a repeated one drops every call.
    pub fn dims<I, S>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.dims = keys.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the unit of a [`ValueHandle`]. Ignored by counters and durations.
    pub fn unit(mut self, unit: Unit) -> Self {
        self.unit = unit;
        self
    }
}

/// What counters, durations and values share: a name and dimension keys
/// validated once, when the handle is made.
#[derive(Clone)]
struct MetricHandle {
    client: Client,
    name: String,
    keys: Vec<String>,
    valid: bool,
}

impl MetricHandle {
    fn new(client: &Client, name: &str, opts: &MetricOptions) -> Self {
        let mut valid = valid_identifier(name) && opts.dims.len() <= MAX_DIMS;
        let mut keys = Vec::with_capacity(opts.dims.len());
        for (i, k) in opts.dims.iter().enumerate() {
            if !valid_identifier(k) || opts.dims[..i].contains(k) {
                valid = false;
            }
            keys.push(format!("{ATTR_DIM_PREFIX}{k}"));
        }
        MetricHandle { client: client.clone(), name: name.to_string(), keys, valid }
    }

    /// A call's attributes: the tier, the name under `name_attr`, one
    /// `cli.dim.<key>` per declared key, the current command and the install
    /// ID. `None` when the call must be dropped: an invalid handle, a value
    /// count that doesn't match the keys, or an invalid value. A value is never
    /// sent as something else, so a bad one can't silently merge into another
    /// series.
    fn attrs(&self, name_attr: &'static str, values: &[&str]) -> Option<Vec<KeyValue>> {
        if !self.valid || values.len() != self.keys.len() {
            return None;
        }
        let core = &self.client.core;
        let mut attrs = Vec::with_capacity(3 + self.keys.len());
        attrs.push(core.tier_attr());
        attrs.push(KeyValue::new(name_attr, self.name.clone()));
        for (key, v) in self.keys.iter().zip(values) {
            if !valid_identifier(v) {
                return None;
            }
            attrs.push(KeyValue::new(key.clone(), (*v).to_string()));
        }
        push_current_command(core, &mut attrs);
        attrs.extend(core.metric_install_attrs());
        Some(attrs)
    }
}

fn push_current_command(core: &Core, attrs: &mut Vec<KeyValue>) {
    if let Some(cmd) = core.current_command() {
        attrs.push(KeyValue::new(ATTR_COMMAND_NAME, cmd.to_string()));
    }
}

/// A vendor-defined counter with named dimensions, made once by
/// [`Client::counter`] and used for every count. Cheap to clone and safe to
/// share between threads; one from a disabled client does nothing.
#[derive(Clone)]
pub struct CounterHandle {
    h: MetricHandle,
}

impl CounterHandle {
    /// Adds `n`, with one value per dimension key declared with
    /// [`MetricOptions::dims`], in the same order. A call with `n == 0`, the
    /// wrong number of values or an invalid one is dropped. Never blocks or
    /// panics into the host CLI.
    pub fn add(&self, n: u64, values: &[&str]) {
        let core = &self.h.client.core;
        crate::safety::guard(Some(&core.counters), || {
            if n == 0 || !core.gate(Tier::Anonymous) {
                return;
            }
            let Some(i) = &core.instruments else { return };
            if let Some(attrs) = self.h.attrs(ATTR_COUNTER_NAME, values) {
                i.counter.add(n, &attrs);
            }
        });
    }
}

/// A vendor-defined duration with named dimensions, made once by
/// [`Client::duration`]. Cheap to clone and safe to share between threads; one
/// from a disabled client does nothing.
#[derive(Clone)]
pub struct DurationHandle {
    h: MetricHandle,
}

impl DurationHandle {
    /// Records `d`, with one value per declared dimension key, in the same
    /// order. A call with a zero `d`, the wrong number of values or an invalid
    /// one is dropped. Never blocks or panics into the host CLI.
    pub fn record(&self, d: Duration, values: &[&str]) {
        let core = &self.h.client.core;
        crate::safety::guard(Some(&core.counters), || {
            if d.is_zero() || !core.gate(Tier::Anonymous) {
                return;
            }
            let Some(i) = &core.instruments else { return };
            if let Some(attrs) = self.h.attrs(ATTR_MEASURE_NAME, values) {
                i.measure.record(d.as_secs_f64() * 1000.0, &attrs);
            }
        });
    }
}

/// A quantity recorded once per run, such as findings per scan or operations
/// scanned, made once by [`Client::value`]. Sent as the `cli.value` histogram,
/// so the server keeps its distribution: percentiles, mean and the share of
/// runs that recorded more than zero.
///
/// **Record zeros**: a run that records nothing isn't counted at all.
#[derive(Clone)]
pub struct ValueHandle {
    h: MetricHandle,
    unit: Unit,
}

impl ValueHandle {
    /// Records `v`, with one value per declared dimension key, in the same
    /// order. A negative or non-finite `v`, the wrong number of values or an
    /// invalid one is dropped. Never blocks or panics into the host CLI.
    pub fn record(&self, v: f64, values: &[&str]) {
        let core = &self.h.client.core;
        crate::safety::guard(Some(&core.counters), || {
            if !v.is_finite() || v < 0.0 || !core.gate(Tier::Anonymous) {
                return;
            }
            let Some(i) = &core.instruments else { return };
            if let Some(mut attrs) = self.h.attrs(ATTR_VALUE_NAME, values) {
                attrs.push(KeyValue::new(ATTR_VALUE_UNIT, self.unit.as_str()));
                i.value.record(v, &attrs);
            }
        });
    }
}

impl Client {
    /// Adds `n` to a vendor-defined product counter, for things the built-in
    /// metrics don't cover ("security schemes seen, by type"). Counters are
    /// summed in memory per name, label and command, and one data point per
    /// combination is sent when the client flushes, so calling this in a hot
    /// loop does not produce one record per call.
    ///
    /// What is sent: the `cli.counter` metric with the name, the optional
    /// label, the name of the command last passed to
    /// [`record_command_invocation`](Client::record_command_invocation) when
    /// there was one, and the CLI version, OS, architecture and CI flag every
    /// metric carries. It carries no session ID, and, at [`Tier::Basic`] and
    /// above, the install ID, so the server can count the installs a metric
    /// reached.
    ///
    /// # WARNING: accepted at every tier, and sent as-is
    ///
    /// Counters (and [durations](Self::record_duration), and the
    /// [`counter`](Self::counter), [`duration`](Self::duration) and
    /// [`value`](Self::value) handles) are accepted at **every** tier,
    /// including [`Tier::Anonymous`], so they are also reported from CI and
    /// from users who granted no consent. Names, labels, dimension keys and
    /// dimension values must therefore be fixed identifiers chosen in code
    /// (`"openapi.scheme"`, `"bearer"`, a severity, a check ID), **never user
    /// input, file paths, host names, URLs, tokens or anything derived from
    /// them.** This SDK does not scrub them: it only drops a call whose value
    /// doesn't match `^[a-z0-9][a-z0-9._-]*$` or is longer than 64 bytes.
    ///
    /// A zero `n`, or an invalid name, is dropped. Use
    /// [`record_counter_with_label`](Self::record_counter_with_label) to split
    /// a counter by a second dimension, or [`counter`](Self::counter) for up
    /// to [`MAX_DIMS`] named ones.
    pub fn record_counter(&self, name: &str, n: u64) {
        self.record_counter_inner(name, n, None);
    }

    /// [`record_counter`](Self::record_counter) split by a label (the HTTP verb
    /// a rule was generated for, say). The label follows the same rules as the
    /// name. A call with an invalid label is dropped too, rather than sent
    /// without it, so a bad label can't silently merge into the unlabelled
    /// counter. An empty label is the same as none.
    pub fn record_counter_with_label(&self, name: &str, n: u64, label: &str) {
        self.record_counter_inner(name, n, Some(label));
    }

    fn record_counter_inner(&self, name: &str, n: u64, label: Option<&str>) {
        let core = &self.core;
        crate::safety::guard(Some(&core.counters), || {
            if n == 0 || !valid_identifier(name) || !core.gate(Tier::Anonymous) {
                return;
            }
            let Some(i) = &core.instruments else { return };
            let mut attrs = vec![core.tier_attr(), KeyValue::new(ATTR_COUNTER_NAME, name.to_string())];
            attrs.extend(core.metric_install_attrs());
            if let Some(label) = label.filter(|l| !l.is_empty()) {
                if !valid_identifier(label) {
                    return;
                }
                attrs.push(KeyValue::new(ATTR_COUNTER_LABEL, label.to_string()));
            }
            push_current_command(core, &mut attrs);
            // The instrument sums in memory and exports one data point per
            // attribute set, so this is cheap and never touches the job queue.
            i.counter.add(n, &attrs);
        });
    }

    /// Records a vendor-defined duration, with the same rules as
    /// [`record_counter`](Self::record_counter): aggregated in memory into a
    /// histogram (milliseconds), sent as one data point per name and label when
    /// the client flushes, and accepted at every tier. A zero duration, or an
    /// invalid name, is dropped.
    pub fn record_duration(&self, name: &str, d: Duration) {
        self.record_duration_inner(name, d, None);
    }

    /// [`record_duration`](Self::record_duration) split by a label, with the
    /// same rules as [`record_counter_with_label`](Self::record_counter_with_label).
    pub fn record_duration_with_label(&self, name: &str, d: Duration, label: &str) {
        self.record_duration_inner(name, d, Some(label));
    }

    fn record_duration_inner(&self, name: &str, d: Duration, label: Option<&str>) {
        let core = &self.core;
        crate::safety::guard(Some(&core.counters), || {
            if d.is_zero() || !valid_identifier(name) || !core.gate(Tier::Anonymous) {
                return;
            }
            let Some(i) = &core.instruments else { return };
            let mut attrs = vec![core.tier_attr(), KeyValue::new(ATTR_MEASURE_NAME, name.to_string())];
            attrs.extend(core.metric_install_attrs());
            if let Some(label) = label.filter(|l| !l.is_empty()) {
                if !valid_identifier(label) {
                    return;
                }
                attrs.push(KeyValue::new(ATTR_MEASURE_LABEL, label.to_string()));
            }
            push_current_command(core, &mut attrs);
            i.measure.record(d.as_secs_f64() * 1000.0, &attrs);
        });
    }

    /// Returns a handle on the vendor counter `name`, for counts split by up
    /// to [`MAX_DIMS`] named dimensions ("vulnerabilities found, by severity
    /// and check"), which a single label can't express:
    ///
    /// ```
    /// # let client = argvio::Client::disabled();
    /// use argvio::MetricOptions;
    ///
    /// let vulns = client.counter("vulns.found", MetricOptions::new().dims(["severity", "check"]));
    /// vulns.add(1, &["high", "bola"]);
    /// ```
    ///
    /// Counted like [`record_counter`](Self::record_counter), at **every**
    /// tier: names, keys and values must be fixed identifiers from code.
    pub fn counter(&self, name: &str, opts: MetricOptions) -> CounterHandle {
        CounterHandle { h: MetricHandle::new(self, name, &opts) }
    }

    /// Returns a handle on the vendor duration `name`, for timings split by up
    /// to [`MAX_DIMS`] named dimensions, with the same rules as
    /// [`counter`](Self::counter).
    pub fn duration(&self, name: &str, opts: MetricOptions) -> DurationHandle {
        DurationHandle { h: MetricHandle::new(self, name, &opts) }
    }

    /// Returns a handle on the per-run value `name`, with the same rules as
    /// [`counter`](Self::counter), and the unit set with
    /// [`MetricOptions::unit`].
    pub fn value(&self, name: &str, opts: MetricOptions) -> ValueHandle {
        ValueHandle { h: MetricHandle::new(self, name, &opts), unit: opts.unit }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handle(name: &str, dims: &[&str]) -> MetricHandle {
        let client = Client::disabled();
        MetricHandle::new(&client, name, &MetricOptions::new().dims(dims.iter().copied()))
    }

    #[test]
    fn handle_validation() {
        assert!(handle("scan.run", &["target"]).valid);
        assert!(handle("scan.run", &["a", "b", "c"]).valid);
        assert!(!handle("scan.run", &["a", "b", "c", "d"]).valid, "too many dims");
        assert!(!handle("Bad Name", &[]).valid);
        assert!(!handle("scan.run", &["Bad Key"]).valid);
        assert!(!handle("scan.run", &["a", "a"]).valid, "repeated key");
    }

    #[test]
    fn attrs_validate_values_and_count() {
        let client = Client::disabled();
        let h = MetricHandle::new(&client, "vulns", &MetricOptions::new().dims(["severity", "check"]));
        assert!(h.attrs(ATTR_COUNTER_NAME, &["high"]).is_none(), "too few values");
        assert!(h.attrs(ATTR_COUNTER_NAME, &["high", "bola", "x"]).is_none(), "too many values");
        assert!(h.attrs(ATTR_COUNTER_NAME, &["high", "Not Valid"]).is_none(), "invalid value");
        let attrs = h.attrs(ATTR_COUNTER_NAME, &["high", "bola"]).unwrap();
        let keys: Vec<&str> = attrs.iter().map(|kv| kv.key.as_str()).collect();
        assert_eq!(keys, vec!["cli.analytics.tier", "cli.counter.name", "cli.dim.severity", "cli.dim.check"]);
    }

    #[test]
    fn units() {
        assert_eq!(Unit::default().as_str(), "1");
        assert_eq!(Unit::Bytes.as_str(), "By");
        assert_eq!(Unit::Percent.as_str(), "%");
    }
}
