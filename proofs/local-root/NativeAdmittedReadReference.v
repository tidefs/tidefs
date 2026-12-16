(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool Lia.
Import ListNotations.

Section Reference.
Context {Bytes Digest : Type}.
Variable digest : Bytes -> Digest.
Variable equal_body : Bytes -> Bytes -> bool.
Variable equal_digest : Digest -> Digest -> bool.
Hypothesis body_eq : forall x y, equal_body x y = true <-> x = y.
Hypothesis digest_eq : forall x y, equal_digest x y = true <-> x = y.
(* Restrict the comparison to observed bytes of the admitted selected object.
   This is the same no-collision premise as for the digest-only reader. *)
Hypothesis selected_digest_exact : forall x selected, digest x = digest selected -> x = selected.

Definition fresh (expected : Bytes) (reference : option Bytes)
    (observed : option (bool * Bytes)) : option Bytes :=
  match observed with
  | Some (true, bytes) =>
      let exact := match reference with
        | Some admitted => equal_body bytes admitted
        | None => equal_digest (digest bytes) (digest expected)
        end in
      if exact then Some bytes else None
  | _ => None
  end.

Theorem authenticated_reference_is_equivalent expected reference observed :
  (forall bytes, reference = Some bytes -> bytes = expected) ->
  fresh expected reference observed = fresh expected None observed.
Proof.
  intros H. destruct observed as [[valid bytes]|]; [|reflexivity].
  destruct valid; [|reflexivity]. simpl.
  destruct reference as [admitted|]; [|reflexivity]. rewrite (H admitted eq_refl).
  destruct (equal_body bytes expected) eqn:B, (equal_digest (digest bytes) (digest expected)) eqn:D;
    try reflexivity.
  - apply body_eq in B. subst bytes. assert (equal_digest (digest expected) (digest expected) = true)
      by (apply digest_eq; reflexivity). congruence.
  - apply digest_eq in D. apply selected_digest_exact in D. subst bytes.
    assert (equal_body expected expected = true) by (apply body_eq; reflexivity). congruence.
Qed.

Theorem returns_observed_complete_bytes expected reference observed delivered :
  fresh expected reference observed = Some delivered -> observed = Some (true, delivered).
Proof.
  destruct observed as [[valid bytes]|]; [|discriminate].
  destruct valid; [|discriminate]. simpl.
  destruct reference as [admitted|].
  - destruct (equal_body bytes admitted); congruence.
  - destruct (equal_digest (digest bytes) (digest expected)); congruence.
Qed.
End Reference.

Fixpoint whole_reference_cost (remaining : nat) (allocations : list nat) : option nat :=
  match allocations with
  | [] => Some remaining
  | cost :: more => if cost <=? remaining then whole_reference_cost (remaining - cost) more else None
  end.

Theorem fitting_is_bounded remaining allocations left :
  whole_reference_cost remaining allocations = Some left ->
  fold_right Nat.add 0 allocations + left = remaining.
Proof.
  revert remaining; induction allocations as [|cost more IH]; intros remaining H; simpl in *.
  - congruence.
  - destruct (cost <=? remaining) eqn:C; [|discriminate].
    apply Nat.leb_le in C. apply IH in H. lia.
Qed.

Print Assumptions authenticated_reference_is_equivalent.
Print Assumptions returns_observed_complete_bytes.
Print Assumptions fitting_is_bounded.
