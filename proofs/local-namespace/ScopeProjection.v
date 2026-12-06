(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool.
(* Filtering a map to the rows outside the operation preserves lookup there.
   The rows may be serialized, parsed, or ordinary key/value pairs. Neither
   sortedness nor uniqueness is needed: find still returns the first match. *)
Section Rows.
Context {R K:Type} (key:R->K) (same:K->K->bool).
Hypothesis reflects : forall a b,same a b=true -> a=b.
Definition lookup q := find (fun r=>same (key r) q).
Definition kept keep := filter (fun r=>keep (key r)).
Lemma projected_lookup (keep:K->bool) q xs : keep q=true -> lookup q (kept keep xs)=lookup q xs.
Proof. intro Q;unfold lookup,kept;induction xs as [|r xs IH];simpl;[reflexivity|]. destruct (keep (key r)) eqn:E;simpl;destruct (same (key r) q) eqn:S;auto. apply reflects in S;congruence. Qed.
Lemma unchanged_lookup keep a b : kept keep a=kept keep b -> forall q,keep q=true -> lookup q a=lookup q b.
Proof. intros E q Q;rewrite <-(projected_lookup keep q a Q),E;apply projected_lookup,Q. Qed.
End Rows.
