; pvg-vk's own kernel (not Apple's): a presented RGBA16Float frame into 8-bit RGBA words for the
; window, each channel as screen.rs's half_byte: NaN and <= 0 to 0, >= 1 to 255, else v * 255
; rounded; alpha 255. Thread (x, y) writes word y * width + x of buffer 0.
source_filename = "to_rgba8.metal"

define void @to_rgba8(ptr addrspace(1) %t, ptr addrspace(1) noalias %out, <2 x i32> %gid, <2 x i32> %size) {
entry:
  %x = extractelement <2 x i32> %gid, i64 0
  %y = extractelement <2 x i32> %gid, i64 1
  %w = extractelement <2 x i32> %size, i64 0
  %s = tail call ptr addrspace(2) @air.get_read_sampler()
  %r = tail call { <4 x float>, i8 } @air.read_texture_2d.v4f32(ptr addrspace(1) %t, ptr addrspace(2) %s, <2 x i32> %gid, <2 x i32> zeroinitializer, i32 0, i32 1)
  %v = extractvalue { <4 x float>, i8 } %r, 0
  %r0 = extractelement <4 x float> %v, i64 0
  %g0 = extractelement <4 x float> %v, i64 1
  %b0 = extractelement <4 x float> %v, i64 2
  %rb = call i32 @byte(float %r0)
  %gb = call i32 @byte(float %g0)
  %bb = call i32 @byte(float %b0)
  %g8 = shl i32 %gb, 8
  %b16 = shl i32 %bb, 16
  %rg = or i32 %rb, %g8
  %rgb = or i32 %rg, %b16
  %word = or i32 %rgb, -16777216
  %row = mul i32 %y, %w
  %i = add i32 %row, %x
  %j = zext i32 %i to i64
  %p = getelementptr inbounds i32, ptr addrspace(1) %out, i64 %j
  store i32 %word, ptr addrspace(1) %p, align 4
  ret void
}

define internal i32 @byte(float %v) {
entry:
  %pos = fcmp ogt float %v, 0.000000e+00
  %a = select i1 %pos, float %v, float 0.000000e+00
  %lt = fcmp olt float %a, 1.000000e+00
  %b = select i1 %lt, float %a, float 1.000000e+00
  %m = fmul float %b, 2.550000e+02
  %h = fadd float %m, 5.000000e-01
  %u = fptoui float %h to i32
  ret i32 %u
}

declare ptr addrspace(2) @air.get_read_sampler()
declare { <4 x float>, i8 } @air.read_texture_2d.v4f32(ptr addrspace(1), ptr addrspace(2), <2 x i32>, <2 x i32>, i32, i32)

!air.kernel = !{!0}
!air.version = !{!30}
!air.language_version = !{!31}
!0 = !{ptr @to_rgba8, !1, !2}
!1 = !{}
!2 = !{!3, !4, !5, !6}
!3 = !{i32 0, !"air.texture", !"air.location_index", i32 0, i32 1, !"air.read", !"air.arg_type_name", !"texture2d<float, read>", !"air.arg_name", !"t"}
!4 = !{i32 1, !"air.buffer", !"air.location_index", i32 0, i32 1, !"air.read_write", !"air.address_space", i32 1, !"air.arg_type_size", i32 4, !"air.arg_type_align_size", i32 4, !"air.arg_type_name", !"uint", !"air.arg_name", !"out"}
!5 = !{i32 2, !"air.thread_position_in_grid", !"air.arg_type_name", !"uint2", !"air.arg_name", !"gid"}
!6 = !{i32 3, !"air.threads_per_grid", !"air.arg_type_name", !"uint2", !"air.arg_name", !"size"}
!30 = !{i32 2, i32 8, i32 0}
!31 = !{!"Metal", i32 4, i32 0, i32 0}
