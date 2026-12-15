(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* One serial, one synchronous worker. Begin covers both an observation and
   an edit. Finish resolves the operation; an uncertain edit stays pending.
   DropMapping abstracts dropping RAM and all completion notification FDs.
   A refusal need not provide file data or acknowledge an uncertain edit.
   Only a committed Return makes this serial available for handback. *)
Record session := Session {
  mapped : bool;
  recalled : bool;
  busy : bool;
  uncertain : bool;
  returned : bool
}.
Definition success_allowed s := mapped s && negb (recalled s) && negb (uncertain s).
Definition give_back s := negb (mapped s) && negb (busy s) && negb (uncertain s).
Inductive event := Begin | Finish (unknown : bool) | Recall | DropMapping | Return.
Definition transition s e :=
  match e with
  | Begin => if success_allowed s && negb (busy s)
      then Session true false true false false else s
  | Finish unknown => if busy s
      then Session (mapped s) (recalled s) false unknown (returned s) else s
  | Recall => Session (mapped s) true (busy s) (uncertain s) (returned s)
  | DropMapping => if busy s then s else
      Session false (recalled s) false (uncertain s) (returned s)
  | Return => if give_back s then Session false true false false true else s
  end.

Theorem recalled_or_unmapped_refuses_reply s :
  recalled s = true \/ mapped s = false -> success_allowed s = false.
Proof. destruct s as [[] [] [] [] []]; cbn; intuition congruence. Qed.

Theorem drop_waits_for_turn s : busy s = true -> transition s DropMapping = s.
Proof. cbn; now intros ->. Qed.

Theorem return_requires_no_mapping_or_pending_edit s :
  returned s = false -> returned (transition s Return) = true ->
  mapped s = false /\ busy s = false /\ uncertain s = false.
Proof. destruct s as [[] [] [] [] []]; cbn; intuition congruence. Qed.

Theorem stopped_worker_never_maps_again s e :
  mapped s = false -> mapped (transition s e) = false.
Proof. destruct s as [[] [] [] [] []], e; cbn; congruence. Qed.

Corollary no_late_reply_after_drop s es : mapped s = false ->
  success_allowed (fold_left transition es s) = false.
Proof.
  revert s; induction es as [|e es IH]; cbn; intros s H.
  - now apply recalled_or_unmapped_refuses_reply; right.
  - apply IH. now apply stopped_worker_never_maps_again.
Qed.

(* Guest unmount drains the FUSE session, not the writer pin. Continuation
   needs a fresh verified quorum view, and cannot reconcile pending edits. *)
Definition remount_on_grant s (handles_closed fresh_view : bool) (grant : nat) :=
  if success_allowed s && negb (busy s) && handles_closed && fresh_view
  then Some (s, grant) else None.

Theorem remount_retains_the_exact_idle_writer s closed verified grant next actual :
  remount_on_grant s closed verified grant = Some (next, actual) ->
  next = s /\ actual = grant /\ mapped s = true /\ recalled s = false /\
  busy s = false /\ uncertain s = false /\ closed = true /\ verified = true.
Proof.
  destruct s as [[] [] [] [] []], closed, verified; cbn; try discriminate.
  all: intros [= <- <-]; repeat split; reflexivity.
Qed.
