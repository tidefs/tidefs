From Stdlib Require Import Arith List.
Import ListNotations.

(* The Rust leaves read the same maintained live-byte field in both paths.
   Mirror and parity use the same bounded sum; wrappers do not change it.
   This model excludes index-accounting errors and media/health semantics. *)
Section Projection.
Variable limit : nat.
Definition sat_add (a b : nat) := Nat.min limit (a + b).
Record Diagnostic := { live : nat; reads : nat }.
Definition add_stats (a b : Diagnostic) : Diagnostic :=
  {| live := sat_add (live a) (live b); reads := reads a + reads b |}.

Lemma sum_projection rows seed :
  live (fold_left add_stats rows seed) =
  fold_left sat_add (map live rows) (live seed).
Proof. revert seed. induction rows; intros; simpl; auto. Qed.

Inductive Device :=
| Leaf (stats : Diagnostic)
| Group (legs : list Diagnostic)
| Wrapper (inner : Device).
Fixpoint diagnostic (d : Device) : Diagnostic :=
  match d with
  | Leaf stats => stats
  | Group legs => fold_left add_stats legs {| live := 0; reads := 0 |}
  | Wrapper inner => diagnostic inner
  end.
Fixpoint placement_bytes (d : Device) : nat :=
  match d with
  | Leaf stats => live stats
  | Group legs => fold_left sat_add (map live legs) 0
  | Wrapper inner => placement_bytes inner
  end.
Theorem placement_uses_same_live_bytes d :
  placement_bytes d = live (diagnostic d).
Proof. induction d; simpl; auto. symmetry. apply sum_projection. Qed.
End Projection.
Print Assumptions placement_uses_same_live_bytes.
