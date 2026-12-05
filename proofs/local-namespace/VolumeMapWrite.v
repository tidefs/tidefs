(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require Frame Row Leaf Catalog PoolTrace FilesystemTrace RootCatalog RootHeader RootReferences.
Import ListNotations.
Record entry := E { ordinal:N; member:Frame.member; place:FilesystemTrace.placement }.
Definition row x := let p:=place x in let ref:=FilesystemTrace.expected p in let k:=Frame.identity ref in Row.R (ordinal x) (FilesystemTrace.address p)
 (FilesystemTrace.allocation p) (Frame.version k) (N.of_nat (Frame.declared ref)) (Frame.code (Frame.ty k)) (Frame.digest ref).
Definition off x := FilesystemTrace.address (place x).
Definition restore m id r := E (Row.ordinal r) m (PoolTrace.volume_place id Frame.Data r).
Definition recover m id c bytes := option_map (map (restore m id)) (Leaf.recover Leaf.format1_payload c bytes).
Definition rows xs := map row xs.
Definition payload xs := Leaf.encode Leaf.volume_tag Leaf.volume_width (map Row.encode (rows xs)).
Definition slot size next x := Frame.slot size (off x)=true /\ (off x<next)%N.
Definition addr size next seen x := Frame.slot size (off x) && (off x<?next)%N && negb (existsb (N.eqb (off x)) seen).
Lemma addr_exact size next seen x : addr size next seen x=true <-> slot size next x /\ ~In (off x) seen.
Proof. unfold addr,slot;rewrite !andb_true_iff,N.ltb_lt,negb_true_iff,<-not_true_iff_false,existsb_exists.
 split;[intros [A H];split;auto;intro I;apply H;exists (off x);auto using N.eqb_refl|intros [A H];split;auto;intros (v&I&E');apply N.eqb_eq in E';congruence]. Qed.
Section Write.
Variable equal:forall x y:entry,{x=y}+{x<>y}.
Definition gate m id size next seen c x := match Row.decode c (Row.encode (row x)) with None=>false|Some r=>if equal (restore m id r) x then addr size next seen x else false end.
Fixpoint check m id size next seen c xs := match xs with []=>true | x::rest=>gate m id size next seen c x && check m id size next (off x::seen) (Row.advance c (row x)) rest end.
Lemma gate_exact m id size next seen c x : Row.fits (row x) -> gate m id size next seen c x=true <->
 Row.admissible c (row x) /\ restore m id (row x)=x /\ slot size next x /\ ~In (off x) seen.
Proof. intro F;unfold gate;assert (D:Row.decode c (Row.encode (row x))=Some (row x) <-> Row.admissible c (row x)) by (rewrite Row.decode_exact,Row.parse_encode by exact F;unfold Row.encode;rewrite Row.pack_length by (apply Row.parts_shaped,F);tauto).
 destruct (Row.decode _ _) as [r|] eqn:R.
 - apply Row.decode_exact in R as [_ [P _]];rewrite Row.parse_encode in P by assumption;subst r;destruct (equal _ _);[rewrite addr_exact|];intuition congruence.
 - intuition congruence. Qed.
Definition canonical m id x := restore m id (row x)=x.
Lemma check_exact m id size next seen c xs : Forall (fun x=>Row.fits (row x)) xs -> NoDup seen -> check m id size next seen c xs=true <->
 Row.accepted c (rows xs) /\ Forall (canonical m id) xs /\ Forall (slot size next) xs /\ NoDup (rev (map off xs)++seen).
Proof. intros F;revert c seen;induction F;intros c seen N;[split;intros;repeat split;auto;constructor|]. cbn [check rows map rev];rewrite <-app_assoc;cbn [app]. rewrite andb_true_iff,gate_exact by exact H.
 split.
 - intros ((A&R&S&I)&C);destruct (proj1 (IHF _ _ (NoDup_cons _ I N)) C) as (Ac&Ca&Sl&U);repeat split;auto;constructor;assumption.
 - intros (A&R&S&U);assert (I:~In (off x) seen) by (assert (N':NoDup (off x::seen)) by (eapply NoDup_app_remove_l;exact U);now inversion N').
   inversion A;subst;inversion R;subst;inversion S;subst;split;[split;[assumption|];split;[assumption|];split;assumption|apply (IHF _ _ (NoDup_cons _ I N));auto]. Qed.
Definition pack m id size next c xs := if check m id size next [] c xs && (length xs <=? Leaf.limit Leaf.format1_payload Leaf.volume_width) then Some (payload xs) else None.
Theorem pack_exact m id size next c xs b : Forall (fun x=>Row.fits (row x)) xs -> pack m id size next c xs=Some b <-> b=payload xs /\
 Row.accepted c (rows xs) /\ Forall (canonical m id) xs /\ Forall (slot size next) xs /\ NoDup (map off xs) /\ length xs<=Leaf.limit Leaf.format1_payload Leaf.volume_width.
Proof. intro F;unfold pack;assert (C: check m id size next [] c xs && (length xs<=?Leaf.limit Leaf.format1_payload Leaf.volume_width)=true <-> (Row.accepted c (rows xs) /\ Forall (canonical m id) xs /\ Forall (slot size next) xs /\ NoDup (rev (map off xs))) /\ length xs <= Leaf.limit Leaf.format1_payload Leaf.volume_width).
 { rewrite andb_true_iff,Nat.leb_le,(check_exact _ _ _ _ _ _ _ F (NoDup_nil _)),app_nil_r;reflexivity. }
 assert (D:NoDup (rev (map off xs)) <-> NoDup (map off xs)) by (split;intro H;[rewrite <-rev_involutive with (l:=map off xs)|];now apply NoDup_rev).
 destruct (_ && _) eqn:G;split;intros;intuition congruence. Qed.
Theorem pack_recovers m id size next c xs b : Forall (fun x=>Row.fits (row x)) xs -> pack m id size next c xs=Some b -> recover m id c b=Some xs.
Proof. intros F W;apply (pack_exact _ _ _ _ _ _ _ F) in W as (->&A&R&_&_&B);unfold recover,payload. rewrite Leaf.full_volume_roundtrip by (unfold rows;rewrite ?length_map;auto using Leaf.format1_volume).
 cbn [option_map];f_equal;unfold rows;rewrite map_map;clear F A B;induction R as [|x xs H R IH];[reflexivity|];cbn [map];change (restore m id (row x)=x) in H;now rewrite H,IH. Qed.
(* A plausible reference to an older data frame can pass the local role and
   bounds checks. Compare with the selected, authenticated manifest before
   consuming ANY source bytes, including synthesizing a hole. *)
Definition source m id size next c cache (observed:option (list N)) := match pack m id size next c cache,observed with Some built,Some bytes=>
 if list_eq_dec N.eq_dec built bytes then true else false | _,_=>false end.
Theorem source_matches m id size next c cache observed : Forall (fun x=>Row.fits (row x)) cache -> source m id size next c cache observed=true ->
 exists bytes,observed=Some bytes /\ recover m id c bytes=Some cache.
Proof. intro F;unfold source;destruct (pack _ _ _ _ _ _) as [b|] eqn:P,observed as [bytes|];try discriminate;destruct (list_eq_dec _ _ _);try discriminate;subst;intros _;exists bytes;split;auto;eapply pack_recovers;eassumption. Qed.
Definition lookup ord xs := find (fun x=>(ordinal x=?ord)%N) xs.
Theorem source_lookup m id size next c cache observed ord : Forall (fun x=>Row.fits (row x)) cache -> source m id size next c cache observed=true ->
 option_map (lookup ord) (match observed with Some b=>recover m id c b|None=>None end)=Some (lookup ord cache).
Proof. intros F S;destruct (source_matches _ _ _ _ _ _ _ F S) as [b [-> R]];now rewrite R. Qed.
Theorem stale_source_refused m id size next c cache bytes authoritative : Forall (fun x=>Row.fits (row x)) cache -> recover m id c bytes=Some authoritative -> cache<>authoritative -> source m id size next c cache (Some bytes)=false.
Proof. intros F R Ne;destruct (source _ _ _ _ _ _ _) eqn:S;auto;destruct (source_matches _ _ _ _ _ _ _ F S) as [b [[= <-] H]];congruence. Qed.
(* Use the held head's catalog, not a catalog/map pointer chosen by the cache.
   The comparison above also applies when the catalog selects an older map. *)
Definition selected hash disk size ctx rs id := match RootCatalog.load hash disk size ctx rs with None=>None |Some es=>
 match Catalog.lookup id es with None=>None|Some e=>match Catalog.volume_link (RootReferences.revision (RootCatalog.get rs RootCatalog.Cat)) e with None=>None|Some r=>
 match FilesystemTrace.fetch hash disk (RootCatalog.who ctx) size (PoolTrace.volume_place id Frame.Metadata r) with Some bytes=>Some (Catalog.capacity e,r,bytes)|_=>None end end end end.
Definition selected_source hash disk size next ctx rs id cache := match selected hash disk size ctx rs id with None=>false|Some (cap,r,b)=>
 source (RootCatalog.who ctx) id size next (Row.C None (Row.revision r) cap Catalog.max_payload) cache (Some b) end.
Theorem head_source hash disk size next ctx rs id cache : Forall (fun x=>Row.fits (row x)) cache -> selected_source hash disk size next ctx rs id cache=true ->
 exists es e r b,RootCatalog.load hash disk size ctx rs=Some es /\ Catalog.lookup id es=Some e /\
 Catalog.volume_link (RootReferences.revision (RootCatalog.get rs RootCatalog.Cat)) e=Some r /\
 FilesystemTrace.fetch hash disk (RootCatalog.who ctx) size (PoolTrace.volume_place id Frame.Metadata r)=Some b /\
 recover (RootCatalog.who ctx) id (Row.C None (Row.revision r) (Catalog.capacity e) Catalog.max_payload) b=Some cache.
Proof. intro F;unfold selected_source,selected;destruct (RootCatalog.load _ _ _ _ _) as [es|] eqn:H;try discriminate;
 destruct (Catalog.lookup _ _) as [e|] eqn:E';try discriminate;destruct (Catalog.volume_link _ _) as [r|] eqn:R;try discriminate;
 destruct (FilesystemTrace.fetch _ _ _ _ _) as [b|] eqn:B;try discriminate. intro S;destruct (source_matches _ _ _ _ _ _ _ F S) as [v [[= <-] V]];exists es,e,r,b;auto. Qed.
End Write.
