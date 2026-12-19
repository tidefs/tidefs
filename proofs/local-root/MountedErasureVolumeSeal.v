(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import DirtyVolumeMap.

(* One already-admitted mounted dirty volume. [fits] is checked on
   each member before any writes. [verified] models the existing Pool
   seal, not a second selector or an observation of volatile writes. *)
Definition funded3 free dependency root pending own grant :=
  length free = 3 /\
  Forall (fun n => GuardedWriteback.fits_member n dependency root pending own grant = true) free.

Theorem every_member_keeps_its_floor free dependency root pending own grant room :
  funded3 free dependency root pending own grant -> In room free ->
  own <= pending /\ pending - own + grant <= room - (dependency + root).
Proof.
  intros [_ H] I. apply Forall_forall with (x:=room) in H; auto.
  apply GuardedWriteback.coupled_preserves_peers in H. tauto.
Qed.

Inductive turn := Dry | Staging | Sealed | Selecting | Verified | Reopen.
Definition successors (old new : nat) (phase : turn) :=
  match phase with Verified => Some new | Reopen => None | _ => Some old end.
Definition covered (phase : turn) :=
  match phase with Sealed | Selecting | Verified => True | _ => False end.
Definition receipt_permitted (phase : turn) := phase = Selecting \/ phase = Verified.
Definition success (phase : turn) := phase = Verified.

Theorem selecting_requires_verified_dependencies phase :
  receipt_permitted phase -> covered phase.
Proof. intros [H|H]; subst phase; exact I. Qed.

Theorem before_selection_does_not_change_live_root old new phase :
  phase = Dry \/ phase = Staging \/ phase = Sealed -> successors old new phase = Some old.
Proof. intros [H|[H|H]]; subst phase; reflexivity. Qed.

Theorem successful_turn_installs_only_its_sealed_root old new phase :
  success phase -> covered phase /\ successors old new phase = Some new.
Proof. unfold success. intros ->; cbn; auto. Qed.

Theorem ambiguity_does_not_install_either_live_view old new :
  successors old new Reopen = None /\ ~ success Reopen.
Proof. cbn. split; [reflexivity|discriminate]. Qed.

Print Assumptions every_member_keeps_its_floor.
Print Assumptions selecting_requires_verified_dependencies.
Print Assumptions before_selection_does_not_change_live_root.
Print Assumptions successful_turn_installs_only_its_sealed_root.
Print Assumptions ambiguity_does_not_install_either_live_view.

(* The dry check can choose the previous publisher. An attempted batch,
   including one with an uncertain outcome, has no fallback transition. *)
Inductive route := Ordinary | Coupled | NoRetry.
Definition select_route (fits : bool) (phase : turn) :=
  match phase with Dry => if fits then Coupled else Ordinary | _ => NoRetry end.

Theorem only_a_dry_refusal_selects_ordinary fits phase :
  select_route fits phase = Ordinary -> fits = false /\ phase = Dry.
Proof. destruct phase, fits; cbn; try discriminate; auto. Qed.
Print Assumptions only_a_dry_refusal_selects_ordinary.
