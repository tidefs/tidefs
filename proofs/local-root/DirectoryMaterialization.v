(* A mounted recovery operation owns the candidate bytes, scope and inode
   until publication of the recovered state. Read/decode validates the
   tree and emits its exact (role, key, checksum) rows in canonical order.
   This model assumes deterministic reads of the same captured bytes. It
   does not model Pool receipt selection, parser conformance, or device I/O. *)
From Stdlib Require Import Lists.List.
Import ListNotations.

Section Directory.
Context {input tree row error : Type}.
Variable decode : input -> (tree * list row) + error.
Variable eq_tree : tree -> tree -> bool.
Hypothesis eq_tree_refl : forall t, eq_tree t t = true.
Variable compare_manifest : list row -> bool.
Variable mismatch : error.

Definition select (t : tree) (rows : list row) : tree + error :=
  if compare_manifest rows then inl t else inr mismatch.

Definition load_twice (source : input) : tree + error :=
  match decode source with
  | inr e => inr e
  | inl (t, _) =>
      match decode source with
      | inr e => inr e
      | inl (reloaded, rows) =>
          if eq_tree t reloaded then select t rows else inr mismatch
      end
  end.

Definition load_once (source : input) : tree + error :=
  match decode source with
  | inr e => inr e
  | inl (t, rows) => select t rows
  end.

Theorem same_tree_or_error source : load_once source = load_twice source.
Proof.
  unfold load_once, load_twice.
  destruct (decode source) as [[t rows]|e]; [now rewrite eq_tree_refl|reflexivity].
Qed.

Theorem exact_rows_required source t rows :
  decode source = inl (t, rows) ->
  load_once source = inl t <-> compare_manifest rows = true.
Proof.
  intros H. unfold load_once, select. rewrite H.
  destruct (compare_manifest rows); split; congruence.
Qed.
End Directory.
