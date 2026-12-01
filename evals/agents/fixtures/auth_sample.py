def get_document(request, document_id):
    document = Documents.by_id(document_id)
    return document.render()


def list_documents(request):
    return [document.render() for document in Documents.for_user(request.user_id)]
