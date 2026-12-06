(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Require Import ExpectedRoot DatasetSelection.
Import ListNotations.
Section Admission.
Context {Digest Id F V:Type} (same:Digest->Digest->bool).
Hypothesis equality : forall d e, same d e=true <-> d=e.
(* The stamp and catalog come from one verified view under the attachment's
   lock. A stale digest never selects an older catalog. *)
Definition catalog := Id->option(row F V).
Definition view := ((nat*Digest)*catalog)%type.
Definition inspected {X} floor want (verified:option view) (use:catalog->X) :=
 match verified with Some(stamp,c) => if admit same floor want (Some stamp)
   then Some(use c) else None | None=>None end.
Lemma inspected_exact {X} floor want verified (use:catalog->X) x :
 inspected floor want verified use=Some x <-> exists g d c,
 verified=Some((g,d),c) /\ floor<=g /\ (want=None \/ want=Some d) /\ use c=x.
Proof. destruct verified as [[[g d] c]|];unfold inspected.
 - destruct (admit _ _ _ _) eqn:E.
   + apply (admits_only_selected same equality) in E as (g' & d' & [= <- <-] & G & D).
     split;[intros [= H];exists g,d,c;auto|].
     intros (g' & d' & c' & [= <- <- <-] & _ & _ & ->). reflexivity.
   + split;[discriminate|intros (g' & d' & c' & [= <- <- <-] & G & D & _)].
     assert (H:admit same floor want (Some(g,d))=true) by (apply (admits_only_selected same equality);exists g,d;auto). congruence.
 - split;[discriminate|intros (? & ? & ? & H & _);discriminate]. Qed.
Theorem geometry_exact floor want verified id m cap :
 inspected floor want verified (fun c=>mount m (option_map for_volume (c id)))=Some([match m with View=>ExposeReader | Edit=>StartTakeover end],Allow cap) <->
 exists g d c, verified=Some((g,d),c) /\ floor<=g /\ (want=None \/ want=Some d) /\ c id=Some(Volume cap).
Proof. rewrite inspected_exact;split;intros (g & d & c & S & G & D & Vv);exists g,d,c;repeat split;auto;[exact (proj1 (volume_mode_exact c id m cap) Vv)|exact (proj2 (volume_mode_exact c id m cap) Vv)]. Qed.
(* The guest service exposes the verified stamp as well as the capacity, but
   neither observation exists when the inspected reader cannot be opened. *)
Definition reader_binding floor want (verified:option view) id :=
 match verified with
 | Some(stamp,c) => if admit same floor want (Some stamp) then
     match c id with Some(Volume cap)=>Some(stamp,cap) | _=>None end else None
 | None=>None end.
Theorem reader_binding_exact floor want verified id g d cap :
 reader_binding floor want verified id=Some((g,d),cap) <-> exists c,
 verified=Some((g,d),c) /\ floor<=g /\ (want=None \/ want=Some d) /\ c id=Some(Volume cap).
Proof. destruct verified as [[[h e] c]|];[|split;[discriminate|intros (? & H & _);discriminate]].
 cbn [reader_binding];split.
 - destruct (admit _ _ _ _) eqn:A;[|discriminate].
   destruct (c id) as [[b f|v]|] eqn:C;try discriminate;intros [= -> -> ->].
   apply (admits_only_selected same equality) in A as (? & ? & [= <- <-] & G & D).
   exists c;auto.
 - intros (c' & [= <- <- <-] & G & D & C).
   assert (admit same floor want (Some(h,e))=true) as A by
     (apply (admits_only_selected same equality);exists h,e;auto).
   now rewrite A,C.
Qed.
Lemma fs_mode {c:catalog} id m obj : mount m (option_map for_filesystem (c id))=
 ([match m with View=>ExposeReader | Edit=>StartTakeover end],Allow obj) <-> c id=Some(Filesystem false obj).
Proof. destruct m;destruct (c id) as [[[] a|v]|];cbn;intuition congruence. Qed.
Theorem mount_exact floor want verified id m obj :
 inspected floor want verified (fun c=>mount m (option_map for_filesystem (c id)))=
 Some([match m with View=>ExposeReader | Edit=>StartTakeover end],Allow obj) <->
 exists g d c, verified=Some((g,d),c) /\ floor<=g /\ (want=None \/ want=Some d) /\ c id=Some(Filesystem false obj).
Proof. rewrite inspected_exact;split;intros (g & d & c & S & G & D & R);exists g,d,c;repeat split;auto;[exact (proj1 (fs_mode (c:=c) id m obj) R)|exact (proj2 (fs_mode (c:=c) id m obj) R)]. Qed.
(* The supervisor supplies the expectation. Setup completion alone never
   makes a posted virtiofs request eligible for a storage reply. *)
Definition file_activation (ready:bool) floor want (verified:option view) id :=
 if ready then inspected floor want verified (fun c=>mount View (option_map for_filesystem (c id))) else None.
Theorem file_activation_exact ready floor want verified id obj :
 file_activation ready floor want verified id=Some([ExposeReader],Allow obj) <-> ready=true /\
 exists g d c, verified=Some((g,d),c) /\ floor<=g /\ (want=None \/ want=Some d) /\ c id=Some(Filesystem false obj).
Proof. destruct ready;cbn [file_activation].
 - rewrite (mount_exact floor want verified id View obj); intuition.
 - split;[discriminate|intros [H _];discriminate]. Qed.
(* Trace attempted socket publication, not just a socket left at return.
   A valid reader can still encounter an occupied name or another bind error. *)
Definition socket_attempt floor want verified id :=
 match reader_binding floor want verified id with
 | Some binding => [binding] | None=>[] end.
Theorem socket_attempt_exact floor want verified id g d cap :
 In ((g,d),cap) (socket_attempt floor want verified id) <-> exists c,
 verified=Some((g,d),c) /\ floor<=g /\ (want=None \/ want=Some d) /\ c id=Some(Volume cap).
Proof. rewrite <- reader_binding_exact; unfold socket_attempt.
 destruct (reader_binding _ _ _ _) as [[[h e] v]|];cbn; intuition congruence. Qed.
Theorem stale_no_socket floor want g d (c:catalog) id : want<>d ->
 socket_attempt floor (Some want) (Some((g,d),c)) id=[].
Proof. intros H;unfold socket_attempt;destruct (reader_binding _ _ _ _) as [[[h e] cap]|] eqn:E;auto.
 apply reader_binding_exact in E as (c' & [= <- <- <-] & _ & D & _); intuition congruence. Qed.
End Admission.
