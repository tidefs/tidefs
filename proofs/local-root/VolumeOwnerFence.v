(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* The fence belongs to the Pool owner, not to an individual volume or its
   dirty map. This model does not decide which root persisted on error. *)
Inductive owner := Live | RequiresReopen.
Inductive barrier_result := Confirmed | Uncertain.
Inductive request := BufferedEdit | Flush (dirty : bool).
Inductive path := Edit | LowerSync | Publish | Refuse.

Definition finish_publication s result :=
  match s, result with
  | Live, Confirmed => Live
  | _, _ => RequiresReopen
  end.

Definition admit s r :=
  match s with
  | RequiresReopen => Refuse
  | Live =>
      match r with
      | BufferedEdit => Edit
      | Flush false => LowerSync
      | Flush true => Publish
      end
  end.

Theorem uncertain_publication_refuses_every_volume_request r :
  admit (finish_publication Live Uncertain) r = Refuse.
Proof. reflexivity. Qed.

Theorem receipts_cannot_clear_a_live_owner_fence results :
  fold_left finish_publication results RequiresReopen = RequiresReopen.
Proof. induction results as [|result rest IH]; simpl; auto. Qed.

Theorem healthy_clean_flush_still_reaches_lower_sync :
  admit Live (Flush false) = LowerSync.
Proof. reflexivity. Qed.

Print Assumptions uncertain_publication_refuses_every_volume_request.
Print Assumptions receipts_cannot_clear_a_live_owner_fence.
Print Assumptions healthy_clean_flush_still_reaches_lower_sync.
