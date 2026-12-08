(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.

Inductive fault := Missing | NotDirectory | Access | NameTooLong | Io | Other.
Inductive lookup_reply := Negative | UncachedError (err : fault).
Definition classify_lookup cause := match cause with
  | Missing => Negative
  | NotDirectory | Access | NameTooLong => UncachedError cause
  | Io | Other => UncachedError Io
  end.
Theorem lookup_preserves_overlong : classify_lookup NameTooLong = UncachedError NameTooLong.
Proof. reflexivity. Qed.
Theorem only_missing_is_negative cause : classify_lookup cause = Negative <-> cause = Missing.
Proof. destruct cause; split; intro H; try discriminate; reflexivity. Qed.

Inductive operation := Attach (id : nat) (image : list nat) | Detach.
Inductive target := Ready | MissingTarget | UnboundLoop | WrongFilesystem
  | UnmountedDeviceAlias | OverlongComponent | LazyInteriorAlias.
Inductive mount_status := Detached | Serving (identity : nat) (image : list nat).
Inductive result := Complete | Refused.
Definition mount_control op path state :=
  match op, path, state with
  | Attach id image, Ready, Detached => (Complete, Serving id image)
  | Detach, Ready, Serving _ _ => (Complete, Detached)
  | _, _, _ => (Refused, state)
  end.
Theorem refusal_unchanged op path before after :
  mount_control op path before = (Refused, after) -> after = before.
Proof. destruct op, path, before; cbn; inversion 1; reflexivity. Qed.
Theorem failed_unmount_then_valid path id bytes : path <> Ready ->
  let '(reply,live) := mount_control Detach path (Serving id bytes) in
  (reply, mount_control Detach Ready live) = (Refused,(Complete,Detached)).
Proof. destruct path; intro N; try reflexivity; contradiction. Qed.

Inductive freeze_state := Running | Frozen.
Inductive ctl := Freeze | Thaw.
Inductive reply := Ack | Unsupported | Invalid | Busy.
Definition control (supported : bool) state command := match state, command with
  | Running, Freeze => if supported then (Ack,Frozen) else (Unsupported,Running)
  | Frozen, Thaw => (Ack,Running)
  | Running, Thaw => (Invalid,Running)
  | Frozen, Freeze => (Busy,Frozen)
  end.
Theorem control_refusal_preserves_state supported state command outcome next :
  control supported state command = (outcome,next) -> outcome <> Ack -> next = state.
Proof. destruct state, command, supported; cbn; intros H N; inversion H; congruence. Qed.
Fixpoint cycles n := match n with 0 => [] | S rest => Freeze :: Thaw :: cycles rest end.
Fixpoint observe supported state commands := match commands with
  | [] => ([],state)
  | command :: rest => let '(result,next) := control supported state command in
    let '(results,final) := observe supported next rest in (result :: results, final)
  end.
Theorem freeze_cycles_leave_running n supported : snd (observe supported Running (cycles n)) = Running.
Proof. destruct supported; induction n; cbn [cycles observe control]; try reflexivity;
  destruct (observe _ Running (cycles n)); exact IHn.
Qed.
Example pinned_reference : observe true Running (cycles 10) = (repeat Ack 20, Running).
Proof. reflexivity. Qed.
Example pinned_refusal : observe false Running (cycles 10) =
  (flat_map (fun _ => [Unsupported;Invalid]) (seq 0 10), Running).
Proof. reflexivity. Qed.
