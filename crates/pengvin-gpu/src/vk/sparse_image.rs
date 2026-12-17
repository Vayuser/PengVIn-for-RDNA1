
pub(crate) fn sparse_images_missing(binding: bool, residency_2d: bool, graphics_sparse: bool) -> Option<&'static str> {
    if !binding {
        Some("sparseBinding")
    } else if !residency_2d {
        Some("sparseResidencyImage2D")
    } else if !graphics_sparse {
        Some("a graphics queue family with VK_QUEUE_SPARSE_BINDING_BIT")
    } else {
        None
    }
}
