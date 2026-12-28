(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* The digest function is abstract. The model requires the digest of the
   exact wire, not the checksum trailer or the selector's receipt digest. *)
Section SelectedCanonicalDigest.
Variable digest : list nat -> nat.
Definition wire (body : list nat) := body ++ [digest body].
Definition encoded_evidence body := digest (wire body).

Inductive outcome := Declined | Uncertain | Verified.
Definition settle (result : outcome) (old : option nat) (body : list nat) :=
  match result with
  | Declined => old
  | Uncertain => None
  | Verified => Some (encoded_evidence body)
  end.

Theorem verified_settles_exact_wire old body :
  settle Verified old body = Some (digest (wire body)).
Proof. reflexivity. Qed.

Theorem refusal_and_uncertainty_do_not_promote old body :
  settle Declined old body = old /\ settle Uncertain old body = None.
Proof. split; reflexivity. Qed.

(* Runtime's expected payload is not permission to reuse a placement.
   A caller that holds a physical grant also needs its own exact birth. *)
Definition usable expected observed (grant_birth selected_birth : nat) :=
  expected = Some (digest observed) /\ grant_birth = selected_birth.

Theorem digest_does_not_authorize_another_birth expected observed grant selected :
  usable expected observed grant selected -> grant <> selected -> False.
Proof. intros [_ Same] Different. exact (Different Same). Qed.
End SelectedCanonicalDigest.

Print Assumptions verified_settles_exact_wire.
Print Assumptions refusal_and_uncertainty_do_not_promote.
Print Assumptions digest_does_not_authorize_another_birth.
