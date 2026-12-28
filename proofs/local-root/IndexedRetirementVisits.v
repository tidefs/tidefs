(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith List Lia.
Import ListNotations.

(* Exact selected births have a reverse address lookup. For a record to
   the left of the requested window only the adjacent one can intersect.
   Omitting keys outside the retirement/support set cannot change a choice. *)
Definition visit (retired anchor ceiling usage bookkeeping : bool) :=
  retired || anchor || ceiling || usage || bookkeeping.
Definition retain r a c u b (current pinned exact queued : bool) :=
  negb (visit r a c u b) || current || pinned || exact || queued.
Theorem sparse_decision r a c u b live pin witness queue :
  visit r a c u b = false -> retain r a c u b live pin witness queue = true.
Proof. unfold retain. intros ->. reflexivity. Qed.
Theorem pinned_never_reusable r a c u b live witness queue :
  retain r a c u b live true witness queue = true.
Proof. unfold retain. rewrite orb_true_r. reflexivity. Qed.
Theorem left_neighbor lo hi a_end b_start : a_end <= b_start -> b_start <= lo ->
  lo < hi -> ~ (lo < a_end).
Proof. lia. Qed.
Theorem outside_right lo hi start : lo < hi -> hi <= start -> ~ start < hi.
Proof. lia. Qed.
Fixpoint cost (xs : list nat) := match xs with [] => 0 | x::rest => x + cost rest end.
Theorem projected_count (old drop kept : list nat) :
  length old = length drop + length kept -> cost old = cost drop + cost kept ->
  (length old - length drop = length kept) /\ (cost old - cost drop = cost kept).
Proof. lia. Qed.
Theorem movement_preserves_cost prefix suffix n :
  cost (prefix ++ n::suffix) = cost (n::prefix ++ suffix).
Proof. induction prefix as [|a rest IH]; simpl; [reflexivity|]. simpl in IH. lia. Qed.

(* The retain-all path already has its explicit sparse edits. A retired
   mark survives exactly when its original birth survives those edits. *)
Definition retained_marks (retired kept : list nat) :=
  filter (fun birth => existsb (Nat.eqb birth) kept) retired.

Theorem retained_mark_iff birth retired kept :
  In birth (retained_marks retired kept) <-> In birth retired /\ In birth kept.
Proof.
  unfold retained_marks. rewrite filter_In, existsb_exists.
  split; intros [R K]; split; try assumption.
  - destruct K as [row [K E]]. apply Nat.eqb_eq in E. now subst row.
  - exists birth. split; [assumption | apply Nat.eqb_refl].
Qed.

Print Assumptions sparse_decision.
Print Assumptions pinned_never_reusable.
Print Assumptions left_neighbor.
Print Assumptions outside_right.
Print Assumptions projected_count.
Print Assumptions movement_preserves_cost.
Print Assumptions retained_mark_iff.


Module VerifyBeforeEncode.
Inductive outcome := NoFit | Unproven | Paid.
Definition gate (fits verified same : bool) :=
    if fits then if verified && same then Paid else Unproven else NoFit.
Definition encode o := match o with Paid => 1 | _ => 0 end.
Definition first a b := match a with Paid => encode a | _ => encode b end.
Theorem at_most_one a b : first a b <= 1.
Proof. destruct a,b; simpl; lia. Qed.
Theorem same_selected_evidence f v s : encode (gate f v s) = 1 ->
 f = true /\ v = true /\ s = true.
Proof. destruct f,v,s; simpl; intuition congruence. Qed.
Theorem no_fit_no_read v s : gate false v s = NoFit.
Proof. reflexivity. Qed.
Print Assumptions at_most_one.
Print Assumptions same_selected_evidence.
Print Assumptions no_fit_no_read.
End VerifyBeforeEncode.

Module RetirementFallbackGate.
(* Each quote owns its own fit decision. A failed named quote neither
   approves nor disproves the independent file-only quote. *)
Definition file_reads (proactive primary_selected file_fits known : bool) :=
  negb proactive && negb primary_selected && file_fits && negb known.
Definition file_only_accept file_fits verified still_current : bool :=
  file_fits && verified && still_current.
Theorem no_fallback_read_without_fit p n k : file_reads p n false k = false.
Proof. destruct p,n,k; reflexivity. Qed.
Theorem failed_named_fit_preserves_file_only_progress :
  file_reads false false true false = true /\ file_only_accept true true true = true.
Proof. split; reflexivity. Qed.
Theorem no_cached_reread p n f : file_reads p n f true = false.
Proof. destruct p,n,f; reflexivity. Qed.
Theorem no_fallback_after_loss f v : file_only_accept f v false = false.
Proof. destruct f,v; reflexivity. Qed.
End RetirementFallbackGate.
