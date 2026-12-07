(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool List.
Import ListNotations.
Local Open Scope N_scope.
(* The control reply and sysfs are trusted kernel observations. Disk sequence
   is unique for disk incarnations within one boot; not a persistent volume ID. *)
Record instance := Instance { device:N; owner:N; boot:N; seq:N }.
Record control := Control { id:N; pid:N; live:bool; fixed:bool }.
Inductive check := SameDevice | SameOwner | Live | Fixed | PositiveOwner.
Definition checks := [SameDevice;SameOwner;Live;Fixed;PositiveOwner].
Definition pass i c k := match k with SameDevice=>device i=?id c |SameOwner=>owner i=?pid c
 |Live=>live c |Fixed=>fixed c |PositiveOwner=>negb (owner i=?0) end.
Definition owns i c := forallb (pass i c) checks.
Lemma owns_exact i c : owns i c=true <-> device i=id c /\ owner i=pid c /\ live c=true /\ fixed c=true /\ owner i<>0.
Proof. unfold owns,checks;cbn [forallb pass];rewrite !andb_true_iff,!N.eqb_eq,negb_true_iff,N.eqb_neq;tauto. Qed.
Record target := Target { pool:N; member:N; volume:N; snapshot:option N }.
Record receipt := Receipt { selected:target; issued:instance }.
Definition mint t i before after := if owns i before && owns i after && negb(seq i=?0) then Some(Receipt t i) else None.
Definition incarnation i current_boot fd_seq := (boot i=?current_boot) && negb(seq i=?0) && (seq i=?fd_seq).
Definition accept r before after current_boot fd_seq := owns (issued r) before && owns (issued r) after && incarnation (issued r) current_boot fd_seq.
Theorem issued_exact t i b a r : mint t i b a=Some r -> selected r=t /\ issued r=i /\ owns i b=true /\ owns i a=true /\ seq i<>0.
Proof. unfold mint;destruct (_ && _) eqn:E;[|discriminate];rewrite !andb_true_iff,negb_true_iff,N.eqb_neq in E;intros [= <-];cbn;tauto. Qed.
Theorem opened_exact r b a boot_now fd : accept r b a boot_now fd=true <->
 owns (issued r) b=true /\ owns (issued r) a=true /\ boot (issued r)=boot_now /\ seq (issued r)<>0 /\ seq (issued r)=fd.
Proof. unfold accept,incarnation;rewrite !andb_true_iff,!N.eqb_eq,negb_true_iff,N.eqb_neq;tauto. Qed.
Corollary no_reuse r b a os fd : boot (issued r)<>os \/ seq (issued r)<>fd -> accept r b a os fd=false.
Proof. intros H;destruct (accept _ _ _ _ _) eqn:E;[apply opened_exact in E;tauto|reflexivity]. Qed.

(* If the notification sink fails after START_DEV, STOP may wait for a
   kernel partition probe. Retire delivered tags without dispatching them. *)
Inductive retiring := Waiting | Fetched (tag:N) | Stopped.
Inductive effect := RefuseTag (tag:N) | BackendCall | Done.
Definition retire e := match e with Waiting=>[]|Fetched t=>[RefuseTag t]|Stopped=>[Done] end.
Lemma closing_never_dispatches es : ~In BackendCall (flat_map retire es).
Proof. induction es as [|e es IH];[simpl;tauto|destruct e;simpl;intuition discriminate]. Qed.
