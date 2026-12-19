(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.
From Stdlib Require Import Arith.PeanoNat.

(* One serial FUSE receiver publishes demand around the callback. A
   scheduler sample controls only admission of the next service tick; a
   tick admitted before demand may still complete. This is not a model
   of queued kernel requests or work detached by a callback. *)
Inductive dispatch := Receiving | InCallback.
Definition demand d := match d with Receiving => false | InCallback => true end.
Definition admits_tick d ready := andb (negb (demand d)) ready.

Theorem callback_demand_defers_next_tick ready :
  admits_tick InCallback ready = false.
Proof. reflexivity. Qed.

Theorem callback_return_restores_idle_admission ready :
  admits_tick Receiving ready = ready.
Proof. reflexivity. Qed.

Print Assumptions callback_demand_defers_next_tick.
Print Assumptions callback_return_restores_idle_admission.

(* Only the managed root writes the owner's existing signal. Unmount
   can detach the path earlier, but the next root cannot start until this
   receiver and its last callback have joined. *)
Inductive managed_root := NoCarrier | RootCarrier (incarnation : nat) (d : dispatch).

Definition root_dispatch root :=
  match root with NoCarrier => Receiving | RootCarrier _ d => d end.

Definition join_root root : option managed_root :=
  match root with
  | RootCarrier _ InCallback => None
  | _ => Some NoCarrier
  end.

Theorem running_root_callback_prevents_reuse incarnation :
  join_root (RootCarrier incarnation InCallback) = None.
Proof. reflexivity. Qed.

Theorem replacement_callback_defers_tick previous next ready :
  join_root (RootCarrier previous Receiving) = Some NoCarrier /\
  admits_tick (root_dispatch (RootCarrier next InCallback)) ready = false.
Proof. split; reflexivity. Qed.

Theorem joined_root_does_not_veto_idle_work ready :
  admits_tick (root_dispatch NoCarrier) ready = ready.
Proof. reflexivity. Qed.

Print Assumptions running_root_callback_prevents_reuse.
Print Assumptions replacement_callback_defers_tick.
Print Assumptions joined_root_does_not_veto_idle_work.

(* One sample at an optional tick's admission cut. The carrier incarnation
   comes from the owner, not a Linux connection number. Coverage includes
   every carrier sharing the owner in the trial. A quiet sample bounds
   neither arrival after the sample nor work already removed from the queue. *)
Inductive channel_sample := Quiet | Readable | Unavailable.

Definition admits_probed_tick d ready roster_complete current observed sample :=
  admits_tick d ready && roster_complete && (current =? observed) &&
  match sample with Quiet => true | _ => false end.

Theorem queued_request_defers_next_tick d ready complete current observed :
  admits_probed_tick d ready complete current observed Readable = false.
Proof. unfold admits_probed_tick. now rewrite andb_false_r. Qed.

Theorem unavailable_probe_does_not_authorize_tick d ready complete current observed :
  admits_probed_tick d ready complete current observed Unavailable = false.
Proof. unfold admits_probed_tick. now rewrite andb_false_r. Qed.

Theorem admitted_tick_uses_current_complete_quiet_sample d ready complete current observed sample :
  admits_probed_tick d ready complete current observed sample = true ->
  d = Receiving /\ ready = true /\ complete = true /\ current = observed /\ sample = Quiet.
Proof.
  unfold admits_probed_tick; rewrite !andb_true_iff, Nat.eqb_eq.
  destruct d, sample; simpl; tauto || intuition discriminate.
Qed.

Theorem current_quiet_sample_preserves_existing_readiness ready current :
  admits_probed_tick Receiving ready true current current Quiet = ready.
Proof. unfold admits_probed_tick; now rewrite Nat.eqb_refl, !andb_true_r. Qed.

Print Assumptions queued_request_defers_next_tick.
Print Assumptions unavailable_probe_does_not_authorize_tick.
Print Assumptions admitted_tick_uses_current_complete_quiet_sample.
Print Assumptions current_quiet_sample_preserves_existing_readiness.
