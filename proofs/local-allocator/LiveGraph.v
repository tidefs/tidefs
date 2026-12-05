(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Lia.
Require Frontier RootCatalog Frame SelectedFile Catalog.
Import ListNotations.

Inductive check := BelowFrontier | FromParentOrNew | NotRepeated | SamePlacement | SameContents.
Definition checks := [BelowFrontier;FromParentOrNew;NotRepeated;SamePlacement;SameContents].
Section Placements.
Context {P K C:Type} (off:P->N) (key:P->K) (contents:P->C).
Variables (eqp:forall x y:P,{x=y}+{x<>y}) (eqk:forall x y:K,{x=y}+{x<>y}) (eqc:forall x y:C,{x=y}+{x<>y}).
Record maps := Maps {place:N->option P; payload:K->option C}.
Definition empty := Maps (fun _=>None) (fun _=>None).
Definition recorded m p := place m (off p)=Some p /\ payload m (key p)=Some (contents p).
Definition extends m m' := (forall a p, place m a=Some p -> place m' a=Some p) /\
 (forall k c, payload m k=Some c -> payload m' k=Some c).
Definition add m p := Maps (fun a=>if N.eq_dec a (off p) then Some p else place m a)
 (fun k=>if eqk k (key p) then Some (contents p) else payload m k).
Definition agrees {T} (eqd:forall x y:T,{x=y}+{x<>y}) old x := match old with None=>true | Some y=>if eqd y x then true else false end.
Lemma agrees_exact {T} eqd old (x:T) : agrees eqd old x=true <-> forall y,old=Some y -> y=x.
Proof. unfold agrees; destruct old as [y|]; [destruct (eqd y x) as [->|Ne]|]; try (split;intros;congruence).
 split;[discriminate|intro H;exfalso;apply Ne;apply H;reflexivity]. Qed.
Definition member a xs := if in_dec N.eq_dec a xs then true else false.
Definition pass parent limit previous seen m p c := match c with
 | BelowFrontier=>(off p<?limit)%N | FromParentOrNew=>(parent<=?off p)%N || member (off p) previous
 | NotRepeated=>negb (member (off p) seen) | SamePlacement=>agrees eqp (place m (off p)) p
 | SameContents=>agrees eqc (payload m (key p)) (contents p) end.
Definition safe parent limit previous seen m p := forallb (pass parent limit previous seen m p) checks.
Lemma safe_exact parent limit prev seen m p : safe parent limit prev seen m p=true <->
 (off p<limit)%N /\ ((parent<=off p)%N \/ In (off p) prev) /\ ~In (off p) seen /\
 (forall q,place m (off p)=Some q -> q=p) /\ (forall c,payload m (key p)=Some c -> c=contents p).
Proof. unfold safe,checks; cbn [forallb pass];rewrite !andb_true_iff,orb_true_iff,N.ltb_lt,N.leb_le,!agrees_exact.
 unfold member; destruct (in_dec _ _ prev),(in_dec _ _ seen);cbn;intuition congruence. Qed.
Lemma add_safe parent limit prev seen m p : safe parent limit prev seen m p=true -> extends m (add m p) /\ recorded (add m p) p.
Proof. rewrite safe_exact. intros (_&_&_&A&Kc). unfold extends,recorded,add; cbn [place payload].
 split;split.
 - intros a q Q;destruct (N.eq_dec a (off p)) as [->|]; [now rewrite (A q Q)|exact Q].
 - intros k v V;destruct (eqk k (key p)) as [->|]; [now rewrite (Kc v V)|exact V].
 - destruct (N.eq_dec _ _);congruence.
 - destruct (eqk _ _);congruence. Qed.
Fixpoint scan parent limit previous xs seen m := match xs with []=>Some m | p::rest=>
 if safe parent limit previous seen m p then scan parent limit previous rest (off p::seen) (add m p) else None end.
Theorem scan_sound parent limit prev xs seen m out : scan parent limit prev xs seen m=Some out ->
 extends m out /\ (forall p,In p xs -> recorded out p /\ (off p<limit)%N /\ ((parent<=off p)%N \/ In (off p) prev)) /\
 NoDup (map off xs) /\ (forall a, In a (map off xs) -> ~In a seen).
Proof. revert seen m; induction xs as [|p xs IH]; intros seen m H;cbn [scan] in H.
 - injection H as ->;unfold extends;cbn;repeat split;intros;try contradiction;auto;constructor.
 - destruct (safe _ _ _ _ _ _) eqn:S;try discriminate. destruct (IH _ _ H) as [[AP AC] [Rest [U Fresh]]].
   destruct (add_safe _ _ _ _ _ _ S) as [[P0 C0] [A C1]]. apply safe_exact in S as [B [Old [New _]]]. split.
   + split;intros;eauto.
   + split;[intros q [<-|Q]; [unfold recorded;auto|now apply Rest]|]. cbn [map]. split.
     * constructor; auto. intro I; apply (Fresh _ I);now left.
     * intros a [<-|J]; [auto|intro I;apply (Fresh _ J);now right]. Qed.
Record state := St {frontier:N; live:list N; retained:maps}.
Definition initial := St Frame.label [] empty.
Definition generation s limit xs := if Frontier.progresses (frontier s) limit then
 option_map (St limit (map off xs)) (scan (frontier s) limit (live s) xs [] (retained s)) else None.
Theorem generation_sound s limit xs out : generation s limit xs=Some out ->
 (frontier s<=limit)%N /\ frontier out=limit /\ live out=map off xs /\ NoDup (live out) /\ extends (retained s) (retained out) /\
 forall p,In p xs -> recorded (retained out) p /\ (off p<limit)%N /\ ((frontier s<=off p)%N \/ In (off p) (live s)).
Proof. unfold generation; destruct (Frontier.progresses _ _) eqn:L;try discriminate.
 destruct (scan _ _ _ _ _ _) eqn:H;intros [= <-]. unfold Frontier.progresses in L; apply N.leb_le in L.
 destruct (scan_sound _ _ _ _ _ _ _ H) as [E [R [U _]]]. cbn; auto 9. Qed.
Lemma generation_dead s limit xs out a : generation s limit xs=Some out -> (a<frontier s)%N -> ~In a (live s) ->
 (a<frontier out)%N /\ ~In a (live out).
Proof. intros G B N0; apply generation_sound in G as (L&F&V&_&_&R);rewrite F,V. split;[lia|].
 intros I; apply in_map_iff in I as [p [<- I]]. specialize (R p I);intuition lia. Qed.
Fixpoint history gens s := match gens with []=>Some s | (limit,xs)::rest=>match generation s limit xs with
 Some next=>history rest next | None=>None end end.
Theorem never_resurrected gens s out a : history gens s=Some out -> (a<frontier s)%N -> ~In a (live s) -> (a<frontier out)%N /\ ~In a (live out).
Proof. revert s;induction gens as [|[lim xs] gens IH];intros s H B X;cbn [history] in H.
 - now injection H as ->.
 - destruct (generation _ _ _) eqn:G;try discriminate. destruct (generation_dead _ _ _ _ _ G B X);now apply (IH _ H). Qed.
Theorem immutable_history gens s out : history gens s=Some out -> extends (retained s) (retained out).
Proof. revert s;induction gens as [|[limit xs] gens IH];intros s H;cbn [history] in H.
 - injection H as ->;unfold extends; auto.
 - destruct (generation _ _ _) eqn:G;try discriminate. apply generation_sound in G as (_&_&_&_&[A C0]&_).
   destruct (IH _ H) as [B D];split;intros;eauto. Qed.

(* Consume the verified allocator of the same root as the catalog. A graph
   walker supplies the visited placements (and may fail before doing so). *)
Variables (hash:Frame.hash_fn) (raw:Frame.disk) (c:RootHeader.context) (size:N)
 (trace:RootCatalog.record -> list Catalog.envelope -> option (list P)).
Definition validate (prev:option state) r es := match Frontier.read_root hash raw c size (RootCatalog.roots r), trace r es with
 | Some limit,Some xs=>generation (match prev with Some s=>s | None=>initial end) limit xs | _,_=>None end.
Theorem recovered_live pre tip v : SelectedFile.recover hash raw c size validate (pre++[tip])=Some v ->
 exists prev limit xs, Frontier.read_root hash raw c size (RootCatalog.roots tip)=Some limit /\
 trace tip (SelectedFile.entries v)=Some xs /\ generation prev limit xs=Some (SelectedFile.state v) /\
 forall p, In p xs -> (off p<limit)%N /\ recorded (retained (SelectedFile.state v)) p.
Proof. intro H;apply RootCatalog.walk_last in H as [before V]. unfold SelectedFile.load,RootCatalog.checked_visit in V.
 destruct (RootCatalog.load _ _ _ _ _) as [es|] eqn:E;try discriminate. unfold SelectedFile.visit,validate in V.
 destruct (Frontier.read_root _ _ _ _ _) as [lim|] eqn:A;try discriminate. destruct (trace _ _) as [xs|] eqn:T;try discriminate.
 destruct (generation _ _ _) as [s|] eqn:G;inversion V;subst v. eexists _,lim,xs;split;[reflexivity|];split;[exact T|];split;[exact G|].
 apply generation_sound in G as (_&_&_&_&_&R);intros p I;destruct (R p I);intuition. Qed.
End Placements.
