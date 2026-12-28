(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool Lia.
Import ListNotations.

(* One native stream, before dispatch. Tokens denote whole frames including
   credentials and extensions. The kernel supplies unique live reply ids.
   No accepted frame changes identity when a predecessor is cancelled. *)
Section Stream.
Variable frame : Type.
Variable unique charge : frame -> nat.
Variable count_limit byte_limit largest : nat.
Fixpoint used (q : list frame) : nat :=
  match q with [] => 0 | f :: rest => charge f + used rest end.
Lemma enqueue_cost q f : used (q ++ [f]) = used q + charge f.
Proof. induction q; simpl; lia. Qed.
Definition room (q : list frame) :=
  (length q <? count_limit) && (used q + largest <=? byte_limit).
Theorem full_frame_is_funded q f :
  room q = true -> charge f <= largest ->
  length (q ++ [f]) <= count_limit /\ used (q ++ [f]) <= byte_limit.
Proof.
  unfold room. rewrite andb_true_iff, Nat.ltb_lt, Nat.leb_le.
  rewrite app_length, enqueue_cost. simpl. lia.
Qed.
Definition may_pass (control allowed dependency gated waiting : bool) :=
  control || (allowed && negb dependency) || negb (gated || waiting).
Theorem held_before_dispatch allowed gated waiting :
  gated = true -> may_pass false allowed true gated waiting = false.
Proof. intros ->. destruct allowed; reflexivity. Qed.
Theorem independent_progress gated waiting :
  may_pass false true false gated waiting = true.
Proof. reflexivity. Qed.

(* An absolute debit for this head, not a simultaneous limit. A completed
   younger edit does not replenish it. Retirement of the head starts the
   next budget. Data reads/observations and control do not use this debit. *)
Definition bypass_edit (remaining : nat) : option nat :=
  match remaining with 0 => None | S n => Some n end.
Definition readonly_turn (remaining : nat) := remaining.
Inductive younger_turns : nat -> nat -> nat -> Prop :=
 | younger_none n : younger_turns n 0 n
 | younger_read n count left : younger_turns n count left ->
     younger_turns (readonly_turn n) count left
 | younger_edit n count left : younger_turns n count left ->
     younger_turns (S n) (S count) left.
Theorem younger_edit_bound limit count left :
  younger_turns limit count left -> count + left = limit.
Proof.
  intro H. induction H as [n | n count left _ IH | n count left _ IH].
  - reflexivity.
  - exact IH.
  - now rewrite Nat.add_succ_l, IH.
Qed.
Theorem no_replenishment_at_zero count left :
  younger_turns 0 count left -> count = 0 /\ left = 0.
Proof. intro H. apply younger_edit_bound in H. lia. Qed.
Theorem deferred_mutation_can_drain_with_disjoint_reads gated waiting :
  may_pass false true false gated waiting = true /\
  readonly_turn 0 = 0 /\ bypass_edit 0 = None.
Proof. split; [reflexivity | split; reflexivity]. Qed.

(* Same exception for ingress and for an indexed replay behind the head.
   None denotes an unclassified/global footprint. A file fsync is still a
   cut for dispatch and for edits; its exact handle is only a read fence. *)
Record footprint := { inode : nat; handle : option nat }.
Inductive predecessor := Unknown | Local (p : footprint) | FileSync (p : footprint).
Definition different_handle a b :=
  match a, b with Some x, Some y => negb (x =? y) | _, _ => true end.
Definition disjoint a b := negb (inode a =? inode b) && different_handle (handle a) (handle b).
Definition crosses r older :=
  match older with Unknown => false | Local p | FileSync p => disjoint r p end.
Definition file_sync older := match older with FileSync _ => true | _ => false end.
Definition file_read_exception (r : option footprint) (older : list predecessor) :=
  match r with Some p => existsb file_sync older && forallb (crosses p) older | None => false end.

(* A parked READ does not acquire a new ordering dependency merely
   because the receiver saw it before a READ seat was available. *)
Definition replay_read (r : option footprint) (older : list predecessor) :=
  match r with Some p => forallb (crosses p) older | None => false end.
Theorem replay_preserves_file_fence r older : existsb file_sync older = true ->
  replay_read r older = file_read_exception r older.
Proof. destruct r; simpl; intros; auto. now rewrite H. Qed.
Theorem replay_requires_every_older r older prior :
  replay_read (Some r) older = true -> In prior older -> crosses r prior = true.
Proof. simpl. rewrite forallb_forall. auto. Qed.
Theorem replay_after_disjoint_write r w : disjoint r w = true ->
  replay_read (Some r) [Local w] = true.
Proof. simpl. intro H. now rewrite H. Qed.
Theorem lookahead_not_another_allocation queued receiver :
  queued <= 2 * receiver -> queued + receiver <= 3 * receiver.
Proof. lia. Qed.

Theorem no_edit_bypasses_a_file_sync older : file_read_exception None older = false.
Proof. reflexivity. Qed.
Theorem file_read_requires_every_older r older prior :
  file_read_exception (Some r) older = true -> In prior older -> crosses r prior = true.
Proof.
  simpl. rewrite andb_true_iff, forallb_forall. intros [_ H] Hin. now apply H.
Qed.
Theorem independent_read_can_cross_deferred_local_and_sync r a b :
  disjoint r a = true -> disjoint r b = true ->
  file_read_exception (Some r) [Local a; FileSync b] = true.
Proof.
  intros Ha Hb. change (disjoint r a && (disjoint r b && true) = true).
  now rewrite Ha, Hb.
Qed.

(* Only the selected complete READ leaves the queue. The original order
   of every older frame (including a mandatory release) is retained. *)
Definition extract_read (older : list frame) (picked : frame) (rest : list frame) :=
  (picked, older ++ rest).
Theorem indexed_read_releases_only_its_charge older picked rest :
  used (older ++ picked :: rest) = charge picked + used (snd (extract_read older picked rest)).
Proof.
  unfold extract_read. cbn [snd]. induction older as [| a older IH].
  - reflexivity.
  - change (charge a + used (older ++ picked :: rest) =
            charge picked + (charge a + used (older ++ rest))).
    lia.
Qed.

(* A mandatory release whose ordinary hold could not allocate retains the
   receiver itself in the inline tail. Readiness is still a predicate of
   the older head; no later ingress can append past the retained receiver. *)
Definition input_available (tail : option frame) :=
  match tail with None => true | Some _ => false end.
Definition next_preserved (older : list frame) (tail : option frame) :=
  match older with
  | f :: rest => (Some f, rest, tail)
  | [] => (tail, [], None)
  end.
Theorem held_receiver_cannot_receive older f :
  input_available (Some f) = false /\
  next_preserved older (Some f) =
    match older with
    | h :: rest => (Some h, rest, Some f)
    | [] => (Some f, [], None)
    end.
Proof. destruct older; auto. Qed.
Theorem receiver_returned_after_dispatch f :
  next_preserved [] (Some f) = (Some f, [], None) /\ input_available None = true.
Proof. split; reflexivity. Qed.

Definition replay (stopped paused gated : bool) (q : list frame) :=
  if stopped || paused || gated then (None, q) else
  match q with [] => (None, []) | f :: rest => (Some f, rest) end.
Theorem replay_preserves_whole_head f rest :
  replay false false false (f :: rest) = (Some f, rest).
Proof. reflexivity. Qed.
Theorem stop_cannot_start_work paused gated q :
  replay true paused gated q = (None, q).
Proof. reflexivity. Qed.
Definition cancel id (q : list frame) := filter (fun f => negb (unique f =? id)) q.
Theorem interruption_preserves_others id q f :
  In f (cancel id q) <-> In f q /\ unique f <> id.
Proof. unfold cancel. rewrite filter_In, negb_true_iff, Nat.eqb_neq. reflexivity. Qed.
Theorem cancellation_is_not_a_second_dispatch id q : cancel id (cancel id q) = cancel id q.
Proof.
  induction q as [|f q IH]; [reflexivity|]. unfold cancel in *; simpl.
  destruct (negb (unique f =? id)) eqn:H; simpl; rewrite ?H, IH; reflexivity.
Qed.
Variable mandatory : frame -> bool.
Definition cancel_native id (q : list frame) :=
  filter (fun f => mandatory f || negb (unique f =? id)) q.
Theorem mandatory_release_survives_interrupt f q :
  mandatory f = true -> In f q -> In f (cancel_native (unique f) q).
Proof. intros H Hin. unfold cancel_native. apply filter_In. split; [exact Hin | now rewrite H]. Qed.
End Stream.

(* Linux can issue a GETXATTR before a write. It observes one inode;
   using this rule for a SETXATTR or a name edit would be unsound. A
   decoded rename in the adapter guards both parents and both dentries. *)
Module AttributeProbe.
Definition pass (read_only fifo_conflict : bool) (touched : list nat) (node : nat) :=
  read_only && negb fifo_conflict && negb (existsb (Nat.eqb node) touched).
Theorem only_disjoint ro conflict nodes node :
  pass ro conflict nodes node = true -> ro = true /\ conflict = false /\ ~ In node nodes.
Proof.
  unfold pass. rewrite !andb_true_iff, !negb_true_iff.
  intros [[Hr Hc] H]. repeat split; auto. intro Hin.
  assert (existsb (Nat.eqb node) nodes = true) by
    (apply existsb_exists; exists node; split; [assumption | apply Nat.eqb_refl]).
  congruence.
Qed.
Theorem independent_preflight a b :
  b <> a -> pass true false [a] b = true.
Proof. intro H. apply Nat.eqb_neq in H. unfold pass. simpl. now rewrite H. Qed.
End AttributeProbe.

(* The poll observation is advisory. Both the receiver and the retained
   stream must reserve on the same Pool word that maintenance uses, before
   consuming a request. Tokens stand for whole frames, not a decoded plan. *)
Module MutationTurn.
Inductive seat := Free | Inventory | Dispatch (id : nat) | Posting (id : nat).
Definition enter (q : list nat) s :=
  match q, s with
  | id :: rest, Free => (rest, Dispatch id)
  | _, _ => (q, s)
  end.
Definition maintain s := match s with Free => Inventory | _ => s end.
Definition finish (post : bool) s :=
  match s with Dispatch id => if post then Posting id else Free | _ => s end.

Theorem racing_manager_keeps_frame q : enter q (maintain Free) = (q, Inventory).
Proof. now destruct q. Qed.
Theorem entered_excludes_manager q rest id :
  enter q Free = (rest, Dispatch id) ->
  q = id :: rest /\ maintain (Dispatch id) = Dispatch id /\
  (forall other, enter other (Dispatch id) = (other, Dispatch id)).
Proof.
  destruct q as [|head tail]; simpl; intro H; inversion H; subst.
  repeat split. intro other. now destruct other.
Qed.
Theorem finish_once post id :
  finish post (Dispatch id) = (if post then Posting id else Free) /\
  (forall again, finish again (finish post (Dispatch id)) = finish post (Dispatch id)).
Proof. destruct post; split; auto. Qed.
Theorem posted_retains_turn q id :
  enter q (maintain (finish true (Dispatch id))) = (q, Posting id).
Proof. now destruct q. Qed.
Theorem synchronous_exit_releases id :
  maintain (finish false (Dispatch id)) = Inventory.
Proof. reflexivity. Qed.
End MutationTurn.

Module PaidReadReplay.
From Coq Require Import Bool.
Definition may_dispatch (seen paid ready opaque conflict : bool) :=
  seen && paid && ready && negb opaque && negb conflict.
Theorem no_unseen_lookahead p r o c : may_dispatch false p r o c = false.
Proof. reflexivity. Qed.
Theorem paid_but_conflicting_never_bypasses s p r o : may_dispatch s p r o true = false.
Proof. destruct s,p,r,o; reflexivity. Qed.
Theorem paid_but_opaque_never_bypasses s p r c : may_dispatch s p r true c = false.
Proof. destruct s,p,r; reflexivity. Qed.
End PaidReadReplay.

(* Reconsidering a paid frame is not a reservation. The same deadline
   that arms the receiver also gates a handoff, even after an early wake. *)
Module ReplayDeadline.
Definition replay (now due : nat) (reserved : bool) (pending : option nat) :=
  if (due <=? now) && reserved then (None, pending) else (pending, None).

Theorem early_wake_preserves_frame now due reserved id :
  now < due -> replay now due reserved (Some id) = (Some id, None).
Proof. intro H. apply Nat.leb_gt in H. unfold replay. now rewrite H. Qed.

Theorem refused_turn_preserves_frame now due id :
  replay now due false (Some id) = (Some id, None).
Proof. unfold replay. now destruct (due <=? now). Qed.

Theorem due_grant_dispatches_exactly_once now due id :
  due <= now ->
  replay now due true (Some id) = (None, Some id) /\
  replay now due true (fst (replay now due true (Some id))) = (None, None).
Proof. intro H. apply Nat.leb_le in H. unfold replay. now rewrite H. Qed.
End ReplayDeadline.
