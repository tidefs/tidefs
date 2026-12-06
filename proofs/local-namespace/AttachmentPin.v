(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require HandleSession CrashFileView.
Import ListNotations.
(* The index key and the handle stored there are independent inputs.  The
   kernel inode number by itself is not a storage handle. *)
Definition pair_guard {A} (both:A->A->A) (dataset inode:A) := both dataset inode.
Section Attachment.
Context {Tag:Type}.
Record handle := H { dataset:list N; inode:N; token:@HandleSession.token Tag }.
Variables (id:list N) (n:N).
Definition scope h := pair_guard andb (if list_eq_dec N.eq_dec (dataset h) id then true else false) (inode h=?n)%N.
Lemma scope_exact h : scope h=true <-> dataset h=id /\ inode h=n.
Proof. unfold scope,pair_guard;rewrite andb_true_iff,N.eqb_eq;destruct (list_eq_dec _ _ _);intuition congruence. Qed.
Variable slots:N->option handle.
Inductive route := NoWriter | Missing | BadIndex | Inspect (h:handle).
Definition admit active := if active:bool then match slots n with
 |Some h=>if scope h then Inspect h else BadIndex |None=>Missing end else NoWriter.
Lemma inspect_exact active h : admit active=Inspect h <-> active=true /\ slots n=Some h /\ dataset h=id /\ inode h=n.
Proof.
 split.
 - destruct active;cbn [admit];try discriminate;destruct (slots n) as [v|];try discriminate.
   destruct (scope v) eqn:S;try discriminate;intros [= <-];apply scope_exact in S;tauto.
 - intros [-> [S [D I]]];cbn [admit];rewrite S.
   assert (scope h=true) as A by (apply scope_exact;auto);now rewrite A.
Qed.
Theorem wrong_index h : slots n=Some h -> (dataset h<>id \/ inode h<>n) -> admit true=BadIndex.
Proof. intros S Bad;cbn [admit];rewrite S;destruct (scope h) eqn:D;auto;apply scope_exact in D;tauto. Qed.
(* An absent request key is not evidence that the writer is bad. An occupied
   slot describing another file is an internal inconsistency, not ENOENT. *)
Definition writer_after r := match r with NoWriter|BadIndex=>false|_=>true end.
Theorem bad_index_fences h : slots n=Some h -> (dataset h<>id \/ inode h<>n) ->
 admit (writer_after (admit true))=NoWriter.
Proof. intros S Bad;rewrite (wrong_index h S Bad);reflexivity. Qed.
Theorem missing_preserves : slots n=None -> admit true=Missing /\ writer_after (admit true)=true.
Proof. intro S;cbn [admit];rewrite S;auto. Qed.
Record pin := P { root_bytes:list N; cached:CrashFileView.view }.
Context {Store:Type}.
Variables (tag:Tag) (eqt:forall x y:Tag,{x=y}+{x<>y}) (store:Store) (get:Store->nat->option pin).
(* Inspect has no remove effect. Its selector is the same one as close; the
   remove argument is unused for Inspect. *)
Definition fetch h := fst (HandleSession.run eqt get (fun s i=>(get s i,s)) tag (token h) HandleSession.Inspect store).
Definition admitted active := match admit active with Inspect h=>option_map (fun v=>(h,v)) (fetch h)|_=>None end.
Theorem selected active h v : admitted active=Some(h,v) -> active=true /\ slots n=Some h /\ dataset h=id /\ inode h=n /\ HandleSession.allocation (token h)=tag /\ get store (HandleSession.serial (token h))=Some v.
Proof. unfold admitted;destruct (admit active) as [ | | |o] eqn:A;try discriminate;apply inspect_exact in A;unfold fetch,HandleSession.run;destruct (eqt _ _) as [T|];cbn;try discriminate;destruct (get _ _) eqn:E;intros [= <- <-];tauto. Qed.
Theorem stale_token epoch weak h : HandleSession.sessions epoch tag weak -> In (token h) weak -> HandleSession.birth (token h)<>epoch -> slots n=Some h -> forall active,admitted active=None.
Proof. intros Hist Has Old S active;destruct (admitted active) as [[q v]|] eqn:A;auto;apply selected in A as (_&Q&_&_&T&_);assert (q=h) by congruence;subst q;apply (HandleSession.token_identity _ _ _ Hist _ Has) in T;tauto. Qed.
End Attachment.

(* A candidate is drawn from the actual attachment row, not a caller's token.
   Refuse to erase anything if even one candidate has a wrong index or an
   unresolvable serial. A sound plan may still run out of serials. *)
Section Retire.
Context {Tag:Type} (id:list N) (resolves:@handle Tag->bool).
Definition valid_row (r:N*@handle Tag) := scope id (fst r) (snd r) && resolves (snd r).
Definition sound rs := forallb valid_row rs.
Inductive reservation := Corrupt | Full | Ready.
Definition reserve rs room := if sound rs then if room:bool then Ready else Full else Corrupt.
Theorem ready_exact rs room : reserve rs room=Ready <-> room=true /\ forall n h,In (n,h) rs -> dataset h=id /\ inode h=n /\ resolves h=true.
Proof. unfold reserve,sound;assert (forallb valid_row rs=true <-> forall n h,In (n,h) rs -> dataset h=id /\ inode h=n /\ resolves h=true) as E.
 { rewrite forallb_forall;split;[intros F n h M;specialize (F _ M)|intros F [n h] M;specialize (F _ _ M)];unfold valid_row in *;cbn [fst snd] in *;rewrite andb_true_iff,scope_exact in *;tauto. }
 destruct (forallb valid_row rs),room;intuition discriminate. Qed.
Theorem corrupt_row rs n h room : In (n,h) rs -> (dataset h<>id \/ inode h<>n \/ resolves h=false) -> reserve rs room=Corrupt.
Proof. intros M C;unfold reserve;destruct (sound rs) eqn:S;auto. unfold sound in S;rewrite forallb_forall in S;specialize (S _ M);unfold valid_row in S;cbn [fst snd] in S;rewrite andb_true_iff,scope_exact in S;intuition congruence. Qed.
Definition writer_after_plan r := match r with Corrupt=>false | Full|Ready=>true end.
Theorem plan_fences_exact rs room : writer_after_plan (reserve rs room)=false <-> sound rs=false.
Proof. unfold reserve;destruct (sound rs),room;cbn;intuition discriminate. Qed.
Theorem full_preserves rs : sound rs=true -> reserve rs false=Full.
Proof. intros H;unfold reserve;now rewrite H. Qed.
End Retire.
