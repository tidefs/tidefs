(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.

Inductive refusal := LogicalQuota | PhysicalSpace.
Inductive observation := Edquot | Enospc.

Definition admit (physical logical : bool) : option refusal :=
  if physical then if logical then None else Some LogicalQuota
  else Some PhysicalSpace.

Definition reply (r : refusal) : observation :=
  match r with LogicalQuota => Edquot | PhysicalSpace => Enospc end.

Definition apply_request {State : Type} (old candidate : State)
    (physical logical : bool) : State * option observation :=
  match admit physical logical with
  | Some refusal => (old, Some (reply refusal))
  | None => (candidate, None)
  end.

Theorem quota_refusal_preserves_accepted_data {State} (old candidate : State) :
  apply_request old candidate true false = (old, Some Edquot).
Proof. reflexivity. Qed.

Theorem physical_refusal_is_not_quota {State} (old candidate : State) logical :
  apply_request old candidate false logical = (old, Some Enospc).
Proof. reflexivity. Qed.

Theorem quota_refusal_never_succeeds {State} (old candidate : State) :
  snd (apply_request old candidate true false) <> None.
Proof. discriminate. Qed.

Print Assumptions quota_refusal_preserves_accepted_data.
Print Assumptions physical_refusal_is_not_quota.
Print Assumptions quota_refusal_never_succeeds.
