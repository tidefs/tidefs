(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive flush_result := Refused (errno : nat) | Unchanged | ChangedOrUnknown.

(* The owner may assert Unchanged only if its locked flush did not
   materialize any buffered file state. Other engines report unknown. *)
Definition owner_report (r : nat + bool) : flush_result :=
  match r with
  | inl error => Refused error
  | inr false => Unchanged
  | inr true => ChangedOrUnknown
  end.

Definition close (r : flush_result) (release_error : option nat)
    (dirty_owners : nat) : option nat * bool * bool * nat :=
  match r with
  | Refused error => (Some error, false, false, dirty_owners)
  | _ =>
    match release_error with
    | Some error => (Some error, false, false, dirty_owners)
    | None => (None, match r with Unchanged => false | _ => true end,
               true, dirty_owners)
    end
  end.

Theorem no_invalidation_only_for_unchanged r owners :
  close r None owners = (None, false, true, owners) -> r = Unchanged.
Proof. destruct r; simpl; congruence. Qed.

Theorem materialized_or_unknown_invalidates owners :
  close ChangedOrUnknown None owners = (None, true, true, owners).
Proof. reflexivity. Qed.

Theorem flush_error_takes_precedence error release owners :
  close (Refused error) release owners = (Some error, false, false, owners).
Proof. reflexivity. Qed.

Theorem close_preserves_dirty_owners r release owners :
  snd (close r release owners) = owners.
Proof. destruct r, release; reflexivity. Qed.

Print Assumptions no_invalidation_only_for_unchanged.
Print Assumptions materialized_or_unknown_invalidates.
Print Assumptions flush_error_takes_precedence.
Print Assumptions close_preserves_dirty_owners.

(* Joining a transfer and verifying the owner seal are separate. A close
   cannot convert either a nonterminal transfer or cancellation into success. *)
Definition hosted_close (terminal live : bool) (materialized : flush_result)
    (dirty_owners : nat) :=
  close (if terminal && live then materialized else Refused 5) None dirty_owners.

Theorem hosted_close_success_requires_terminal_live terminal live materialized owners invalidate :
  hosted_close terminal live materialized owners = (None, invalidate, true, owners) ->
  terminal = true /\ live = true /\ (materialized = Unchanged \/ materialized = ChangedOrUnknown).
Proof.
  destruct terminal, live, materialized; cbn [hosted_close andb close];
    intro H; try discriminate; auto.
Qed.

Theorem hosted_close_preserves_dirty_owners terminal live materialized owners :
  snd (hosted_close terminal live materialized owners) = owners.
Proof. apply close_preserves_dirty_owners. Qed.

Print Assumptions hosted_close_success_requires_terminal_live.
Print Assumptions hosted_close_preserves_dirty_owners.

(* A busy try-lock is a clean refusal only before a provider owns the
   write. The ordinary close still supplies its own result. *)
Definition close_after_busy (posted : bool) ordinary owners :=
  if posted then close (Refused 5) None owners else close ordinary None owners.

Theorem busy_before_post_uses_ordinary_close ordinary owners :
  close_after_busy false ordinary owners = close ordinary None owners.
Proof. reflexivity. Qed.

Theorem busy_after_post_cannot_retry_or_acknowledge ordinary owners :
  close_after_busy true ordinary owners = (Some 5, false, false, owners).
Proof. reflexivity. Qed.

Print Assumptions busy_before_post_uses_ordinary_close.
Print Assumptions busy_after_post_cannot_retry_or_acknowledge.
