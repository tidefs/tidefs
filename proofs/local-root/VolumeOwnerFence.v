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

(* Refinement: Pool::mutation_requires_reopen reflects the lower gate
   after failed marker verification. PoolRuntime combines it with its own
   publication latch before either buffered admission or barrier dispatch.
   Reopen and explicit device lifecycle recovery are outside this model. *)
Definition effective_owner (runtime_fence pool_fence : bool) :=
  if orb runtime_fence pool_fence then RequiresReopen else Live.

Theorem pool_fence_refuses_every_volume_request runtime_fence r :
  admit (effective_owner runtime_fence true) r = Refuse.
Proof. destruct runtime_fence; reflexivity. Qed.

Theorem healthy_gates_preserve_clean_barrier :
  admit (effective_owner false false) (Flush false) = LowerSync.
Proof. reflexivity. Qed.

Print Assumptions pool_fence_refuses_every_volume_request.
Print Assumptions healthy_gates_preserve_clean_barrier.
Print Assumptions uncertain_publication_refuses_every_volume_request.
Print Assumptions receipts_cannot_clear_a_live_owner_fence.
Print Assumptions healthy_clean_flush_still_reaches_lower_sync.
