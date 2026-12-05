(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require Frame Row Catalog RootCatalog RootHeader RootReferences SelectedFile FilesystemTrace PoolTrace ManifestAppend VolumeRange VolumeMapWrite VolumeAppend.
Import ListNotations.
(* The manifest, catalog and allocator are later append slots. The lifecycle
   frame is retained on updates. Label sectors are outside this frame disk. *)
Fixpoint suffix next disk (images:list (list N)) := match images with []=>disk | im::rest=>suffix (next+Frame.block)%N (ManifestAppend.append disk next im) rest end.
Lemma suffix_before next disk images a : (a<next)%N -> suffix next disk images a=disk a.
Proof. revert next disk;induction images as [|im rest IH];intros next disk A;[reflexivity|]. cbn [suffix];rewrite IH by (unfold Frame.block;lia). unfold ManifestAppend.append;destruct (N.eqb_spec a next);lia || reflexivity. Qed.
Lemma slots_before hash size id g t replies start disk us after last ps : VolumeAppend.stage hash size id g t replies start disk us=Some (after,last,ps) ->
 forall i p,In (i,p) ps -> (FilesystemTrace.address p<last)%N.
Proof. revert start disk after last ps;induction us as [|[j bytes] rest IH];intros start disk after last ps C i p I;cbn [VolumeAppend.stage] in C;[injection C as <- <- <-;contradiction|].
 destruct (VolumeAppend.receipt _ _ _ _ _ _ _ _) as [[[q n] seen]|] eqn:R;try discriminate;destruct (VolumeAppend.stage _ _ _ _ _ _ _ _ _) as [[[after' last'] rs]|] eqn:S;try discriminate;injection C as <- <- <-.
 destruct (VolumeAppend.receipt_exact _ _ _ _ _ _ _ _ _ _ _ _ R) as (ref&->&->&_). destruct (VolumeAppend.prefix_unchanged _ _ _ _ _ _ _ _ _ _ _ _ S) as [_ End].
 destruct I as [[= <- <-]|I];cbn [FilesystemTrace.address];[repeat split;try reflexivity;unfold Frame.block in *;nia|].
 exact (IH _ _ _ _ _ S i p I). Qed.
Definition latest {P:Type} (old:nat->option P) (ps:list (nat*P)) i := VolumeRange.install old ps i.
Lemma installed_origin {P} (old:nat->option P) ps i (p:P) : latest old ps i=Some p -> old i=Some p \/ In (i,p) ps.
Proof. revert old;induction ps as [|[j q] ps IH];intros old H;[now left|]. unfold latest in H;cbn [VolumeRange.install] in H;destruct (IH _ H) as [N|I];[destruct (Nat.eqb_spec i j);[injection N as <-;subst;now right;left|now left]|now right;right]. Qed.
Theorem suffix_byte hash m size id g t replies start disk us after last ps imgs page cap pos input q old holes : 0<page -> pos+length input<=cap -> q<cap ->
 (forall i p,old i=Some p -> (FilesystemTrace.address p<start)%N) -> Forall (VolumeAppend.native id g) us ->
 let read d:=FilesystemTrace.fetch hash d m size in VolumeRange.plan (VolumeRange.view (read disk) holes old) page cap pos input=Some us ->
 VolumeAppend.stage hash size id g t replies start disk us=Some (after,last,ps) ->
 option_map (fun bytes=>nth (q mod page) bytes 0%N) (VolumeRange.view (read (suffix last after imgs)) holes (latest old ps) (q/page))=
 if (pos<=?q) && (q<?pos+length input) then Some (nth (q-pos) input 0%N) else option_map (fun bytes=>nth (q mod page) bytes 0%N) (VolumeRange.view (read disk) holes old (q/page)).
Proof. intros P B Q Past Types;cbv zeta;intros Plan W;cbn beta in *;rewrite <-(VolumeAppend.appended_byte hash m size id g t replies start disk page cap pos input us after last ps q old holes P B Q Past Types Plan W);f_equal.
 unfold VolumeRange.view;change (VolumeRange.install old ps) with (latest old ps);destruct (latest old ps (q/page)) as [p|] eqn:L;auto;apply VolumeAppend.fetch_at,suffix_before.
 destruct (installed_origin _ _ _ _ L) as [O|I];[specialize (Past _ _ O);destruct (VolumeAppend.prefix_unchanged _ _ _ _ _ _ _ _ _ _ _ _ W) as [_ End];lia|exact (slots_before _ _ _ _ _ _ _ _ _ _ _ _ W _ _ I)]. Qed.

(* Preview the actual proposed catalog and map, after the allocator append;
   then reread every changed ordinal through that recovered mapping. *)
Definition agree (read:nat->option (list N)) (us:VolumeAppend.blocks) := forallb (fun u=>match read (fst u) with Some bytes=>Frame.equal bytes (snd u)|None=>false end) us.
Lemma agree_exact read us : agree read us=true <-> forall i b,In (i,b) us -> read i=Some b.
Proof. unfold agree;rewrite forallb_forall;split;[intros F i b I;specialize (F _ I);cbn in F;destruct (read i);try discriminate;apply Frame.equal_true in F;congruence|intros F [i b] I;cbn;rewrite (F i b I);apply Frame.equal_true;reflexivity]. Qed.
Definition map_at hash disk size ctx (id:list N) cache i := match VolumeMapWrite.lookup (N.of_nat i) cache with Some e=>FilesystemTrace.fetch hash disk (RootCatalog.who ctx) size (VolumeMapWrite.place e)|_=>None end.
Definition preview eqe hash disk size next ctx rs id cap cache us := match VolumeMapWrite.selected hash disk size ctx rs id with
 |Some (actual,r,bytes)=> (actual=?cap)%N && VolumeMapWrite.source eqe (RootCatalog.who ctx) id size next (Row.C None (Row.revision r) actual Catalog.max_payload) cache (Some bytes) && agree (map_at hash disk size ctx id cache) us |None=>false end.
Definition mapped hash disk size ctx es parent id := match Catalog.lookup id es with Some e=>match Catalog.volume_link parent e with Some r=>
 match FilesystemTrace.fetch hash disk (RootCatalog.who ctx) size (PoolTrace.volume_place id Frame.Metadata r) with Some b=>
 VolumeMapWrite.recover (RootCatalog.who ctx) id (Row.C None (Row.revision r) (Catalog.capacity e) Catalog.max_payload) b|None=>None end|None=>None end|None=>None end.
Theorem preview_catalog eqe hash disk size next ctx rs id cap cache us : Forall (fun x=>Row.fits (VolumeMapWrite.row x)) cache -> preview eqe hash disk size next ctx rs id cap cache us=true -> exists es,
 RootCatalog.load hash disk size ctx rs=Some es /\ mapped hash disk size ctx es (RootReferences.revision (RootCatalog.get rs RootCatalog.Cat)) id=Some cache /\ forall i b,In (i,b) us -> map_at hash disk size ctx id cache i=Some b.
Proof. intro F;unfold preview,VolumeMapWrite.selected;destruct (RootCatalog.load _ _ _ _ _) as [es|] eqn:C;try discriminate;destruct (Catalog.lookup _ _) as [e|] eqn:E;try discriminate;
 destruct (Catalog.volume_link _ _) as [r|] eqn:R;try discriminate;destruct (FilesystemTrace.fetch _ _ _ _ _) as [b|] eqn:B;try discriminate;rewrite !andb_true_iff,agree_exact;intros [[_ S] A];exists es;split;auto;split;auto.
 unfold mapped;rewrite E,R,B;destruct (VolumeMapWrite.source_matches _ _ _ _ _ _ _ _ F S) as [bytes [[= <-] Good]];exact Good. Qed.
Section Selected.
Context {S:Type} (hash:Frame.hash_fn) (disk:Frame.disk) (size:N) (ctx:RootHeader.context)
 (validate:option S->RootCatalog.record->list Catalog.envelope->option S).
Definition observed (v:@SelectedFile.view S) id i := match mapped hash disk size ctx (SelectedFile.entries v) (SelectedFile.revision (SelectedFile.source v)) id with Some cache=>map_at hash disk size ctx id cache i|None=>None end.
Theorem selected_updates eqe pre tip v next id cap cache us : Forall (fun x=>Row.fits (VolumeMapWrite.row x)) cache ->
 preview eqe hash disk size next ctx (RootCatalog.roots tip) id cap cache us=true -> SelectedFile.recover hash disk ctx size validate (pre++[tip])=Some v ->
 forall i b,In (i,b) us -> observed v id i=Some b.
Proof. intros F P R i b I;destruct (preview_catalog _ _ _ _ _ _ _ _ _ _ _ F P) as (es&C&M&A);apply SelectedFile.last_view in R as [V L];rewrite C in L;injection L as Entries;unfold observed;rewrite <-Entries,V;unfold SelectedFile.revision;rewrite M;now apply A. Qed.
Theorem selected_range eqe pre tip v next id cap cache us page pos input q prior : Forall (fun x=>Row.fits (VolumeMapWrite.row x)) cache ->
 preview eqe hash disk size next ctx (RootCatalog.roots tip) id cap cache us=true -> SelectedFile.recover hash disk ctx size validate (pre++[tip])=Some v ->
 0<page -> pos+length input<=N.to_nat cap -> pos<=q<pos+length input -> VolumeRange.plan prior page (N.to_nat cap) pos input=Some us ->
 option_map (fun b=>nth (q mod page) b 0%N) (observed v id (q/page))=Some (nth (q-pos) input 0%N).
Proof. intros F P R Pg B Q Plan. assert (I:In (q/page) (VolumeRange.ordinals page pos (length input))) by (apply VolumeRange.indices;[exact Pg|pose proof (Nat.div_mod q page ltac:(lia));pose proof (Nat.mod_upper_bound q page ltac:(lia));nia]).
 pose proof (VolumeRange.planned_ids _ _ _ _ _ _ _ Plan) as Ids;rewrite <-Ids in I;apply in_map_iff in I as [[i b] [At InU]];cbn in At;subst i.
 rewrite (selected_updates _ _ _ _ _ _ _ _ _ F P R _ _ InU).
 assert (V:VolumeRange.overlay prior us (q/page)=Some b).
 { clear -InU Ids. assert (U:NoDup (map fst us)) by (rewrite Ids;apply VolumeRange.no_repeats).
   clear Ids;revert InU U;induction us as [|[j a] rest IH];intros InU U;[contradiction|]. cbn in U;inversion U as [|? ? Fresh Nd];subst;cbn [In] in InU;destruct InU as [[= <- <-]|Tail];cbn [VolumeRange.overlay];[now rewrite Nat.eqb_refl|]. destruct (Nat.eqb_spec (q/page) j);[subst;exfalso;apply Fresh;now apply in_map with (f:=@fst nat (list N)) in Tail|]. apply IH;auto. }
 pose proof (VolumeRange.bytes_after 0%N prior page (N.to_nat cap) pos input us q Pg B ltac:(lia) Plan) as Byte;rewrite V in Byte;destruct (Nat.leb_spec pos q),(Nat.ltb_spec q (pos+length input));cbn in *;auto;lia. Qed.
End Selected.
