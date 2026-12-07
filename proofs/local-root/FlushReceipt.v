(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Bool Lia.
Require Import RootPublication.

(* The backend returns one outcome for this request. A canonical backend
   projects the generation of that stamp; an unversioned backend returns
   None on success. A failure has no field from which to report a root. *)
Definition project_with {X S Y G:Type} (map_ok:(S->G)->X->Y) generation outcome :=
 map_ok generation outcome.
Definition receipt {S G E:Type} (generation:S->G) (outcome:E+S) : E+option G :=
 project_with (fun f r=>match r with inl e=>inl e|inr s=>inr (Some (f s)) end) generation outcome.
Theorem versioned_exact {S G E:Type} (generation:S->G) (outcome:E+S) g :
 receipt generation outcome=inr (Some g) <-> exists s,outcome=inr s /\ generation s=g.
Proof. destruct outcome as [e|s];cbn;split.
 - discriminate.
 - intros (t&H&_);discriminate.
 - intros [= H];exists s;auto.
 - intros (t&[= <-]&->);reflexivity. Qed.
Theorem refused_exact {S G E:Type} (generation:S->G) (outcome:E+S) e :
 receipt generation outcome=inl e <-> outcome=inl e.
Proof. destruct outcome;cbn;intuition congruence. Qed.
(* The backend first borrows its already-held writer. An error there has no
   stamp and does not invoke the member flush. No acquisition or promotion. *)
Definition with_writer {A W O:Type} (bind:A->(W->O)->O) (access:A) (next:W->O) := bind access next.
Definition authorized {W S G E:Type} (access:E+W) (flush:W->E+S) (generation:S->G) : E+option G :=
 with_writer (fun a k=>match a with inl e=>inl e|inr w=>k w end) access (fun w=>receipt generation (flush w)).
Theorem no_writer {W S G E:Type} (denied:E) (flush:W->E+S) (generation:S->G) :
 authorized (inl denied) flush generation=inl denied.
Proof. reflexivity. Qed.
Theorem authorized_exact {W S G E:Type} (access:E+W) (flush:W->E+S) (generation:S->G) g :
 authorized access flush generation=inr (Some g) <-> exists w s, access=inr w /\ flush w=inr s /\ generation s=g.
Proof. destruct access as [e|w];cbn [authorized with_writer].
 - split;[discriminate|intros (?&?&H&_);discriminate].
 - rewrite versioned_exact;split;[intros (s&F&Gv);exists w,s;auto|intros (x&s&[= <-]&F&Gv);exists s;auto]. Qed.

(* Descendants include arbitrary later crash cuts (not only successful
   writes), and repairs. This is a generation floor, not byte persistence. *)
Inductive later : disk -> nat -> disk -> nat -> Prop :=
| Here d f : later d f d f
| Write d f x g cut : later d f x g -> (highest x=0 \/ mirrored x (highest x)) ->
    later d f (publish x (S (highest x)) cut) (after_reply g (S (highest x)) cut)
| Repair d f x h g dest o : later d f x h ->
    x (Nat.odd g) (other dest)=Valid g -> x (Nat.odd g) dest<>Valid g ->
    later d f (repair x g dest o) h.
Lemma later_preserves d f x h : later d f x h -> reachable d f -> reachable x h /\ f<=h.
Proof. intros L R;induction L as [|d f x g t H IH Ready|d f x g k dest o H IH S D].
 - auto.
 - destruct (IH R) as [G FG];split;[now apply Rotate|]. destruct t;cbn;try assumption.
   destruct (durable_pair _ _ G) as [->|[w [Bound Mirrored]]];[lia|]. pose proof (mirror_le_highest _ _ Mirrored);lia.
 - destruct (IH R);split;[eapply Stabilize;eassumption|assumption]. Qed.
Theorem flushed_floor d f x h selected (reply:option nat) : reachable d f ->
 @receipt nat nat unit (fun g=>g) (inr f)=inr reply -> later d f x h ->
 select x=Some selected -> reply=Some f /\ f<=selected.
Proof. intros R E L S;inversion E;subst;destruct (later_preserves _ _ _ _ L R) as [X F];
 pose proof (no_acknowledged_rollback _ _ _ X S);split;[reflexivity|lia]. Qed.
